use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc, Arc,
    },
    thread,
    time::Duration,
};
use terminal_runtime::inference::{
    BackendOutput, Cancellation, Capabilities, Error, Finished, Inference, InferenceBackend,
    MemoryProfile, Request, State, VerifiedPackage, MAX_CONTEXT_TOKENS, MAX_DEADLINE,
    MAX_OUTPUT_BYTES, MAX_OUTPUT_TOKENS, MAX_PROMPT_BYTES, MAX_THREADS, MAX_TOOL_ROUNDS,
};

struct Handle(Arc<AtomicUsize>);

impl Drop for Handle {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

struct Backend {
    handle: Option<Handle>,
    handles: Arc<AtomicUsize>,
    entered: mpsc::Sender<usize>,
    release: mpsc::Receiver<()>,
    cooperative: bool,
    output: &'static str,
    fail_load: bool,
    fail_unload: bool,
}

impl InferenceBackend for Backend {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            context_tokens: 2048,
            output_tokens: u32::MAX,
            threads: u32::MAX,
        }
    }

    fn load(&mut self, _: &VerifiedPackage) -> Result<(), &'static str> {
        self.handles.fetch_add(1, Ordering::SeqCst);
        self.handle = Some(Handle(self.handles.clone()));
        if self.fail_load {
            Err("load failed")
        } else {
            Ok(())
        }
    }

    fn generate(
        &mut self,
        request: &Request,
        cancel: &Cancellation,
    ) -> Result<BackendOutput, &'static str> {
        self.entered.send(request.prompt.capacity()).unwrap();
        self.release.recv().unwrap();
        if self.cooperative && cancel.is_cancelled() {
            return Err("cancelled");
        }
        let mut text = String::with_capacity(MAX_OUTPUT_BYTES * 2);
        text.push_str(self.output);
        Ok(BackendOutput {
            text,
            output_tokens: 1,
        })
    }

    fn unload(&mut self) -> Result<(), &'static str> {
        if self.fail_unload {
            return Err("unload failed");
        }
        self.handle = None;
        Ok(())
    }
}

fn setup(
    cooperative: bool,
) -> (
    Inference<Backend>,
    mpsc::Receiver<usize>,
    mpsc::Sender<()>,
    Arc<AtomicUsize>,
) {
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let handles = Arc::new(AtomicUsize::new(0));
    let backend = Backend {
        handle: None,
        handles: handles.clone(),
        entered: entered_tx,
        release: release_rx,
        cooperative,
        output: "answer",
        fail_load: false,
        fail_unload: false,
    };
    (Inference::new(backend), entered_rx, release_tx, handles)
}

fn package() -> VerifiedPackage {
    VerifiedPackage {
        digest: [42; 32],
        memory: MemoryProfile {
            weights_resident: 100,
            kv_cache: 20,
            compute_buffers: 30,
            native_overhead: 10,
            terminal_reserved: 40,
        },
    }
}

fn request() -> Request {
    Request {
        prompt: "hello".into(),
        context_tokens: 100,
        output_tokens: 10,
        output_bytes: 100,
        tool_rounds: 0,
        threads: 2,
        deadline: Duration::from_secs(30),
    }
}

#[test]
fn queued_strings_are_exactly_sized_and_completion_keeps_lease() {
    let (mut inference, entered, release, handles) = setup(false);
    inference.verified(package()).unwrap();
    inference.load(200).unwrap();

    let mut r = request();
    r.prompt.reserve(MAX_PROMPT_BYTES * 2);
    assert!(r.prompt.capacity() > MAX_PROMPT_BYTES);
    let prompt_len = r.prompt.len();
    let (generation, work) = inference.begin(r).unwrap();
    let worker = thread::spawn(move || work.run());
    assert_eq!(entered.recv().unwrap(), prompt_len);
    release.send(()).unwrap();
    worker.join().unwrap();

    assert!(matches!(inference.begin(request()), Err(Error::Busy)));
    assert_eq!(inference.unload(), Err(Error::Busy));
    assert_eq!(inference.reserved_bytes(), 160);
    assert_eq!(handles.load(Ordering::SeqCst), 1);
    match inference.finish().unwrap() {
        Finished::Reply(reply) => {
            assert_eq!(reply.generation, generation);
            assert_eq!(reply.output.text, "answer");
            assert_eq!(reply.output.text.capacity(), reply.output.text.len());
        }
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(inference.reserved_bytes(), 160);
    inference.unload().unwrap();
    assert_eq!(inference.reserved_bytes(), 0);
    assert_eq!(handles.load(Ordering::SeqCst), 0);
}

#[test]
fn noncooperative_call_remains_accounted_and_stale_reply_is_suppressed() {
    let (mut inference, entered, release, handles) = setup(false);
    assert_eq!(inference.state(), State::NotInstalled);
    inference.downloading().unwrap();
    assert_eq!(inference.state(), State::Downloading);
    inference.verified(package()).unwrap();
    assert_eq!(inference.state(), State::Verified);
    assert_eq!(inference.load(199), Err(Error::ResourceUnavailable));
    assert_eq!(handles.load(Ordering::SeqCst), 0);
    inference.load(200).unwrap();
    assert_eq!(inference.state(), State::Ready);
    assert_eq!(inference.reserved_bytes(), 160);
    let (generation, work) = inference.begin(request()).unwrap();
    let worker = thread::spawn(move || work.run());
    entered.recv().unwrap();
    inference.cancel(generation).unwrap();
    assert!(matches!(inference.begin(request()), Err(Error::Busy)));
    assert_eq!(inference.unload(), Err(Error::Busy));
    assert_eq!(inference.remove(), Err(Error::Busy));
    assert_eq!(inference.evict_idle(Duration::ZERO), Err(Error::Busy));
    assert!(inference.finish().is_none());
    assert_eq!(inference.reserved_bytes(), 160);
    assert_eq!(handles.load(Ordering::SeqCst), 1);
    release.send(()).unwrap();
    worker.join().unwrap();
    assert!(
        matches!(inference.finish(), Some(Finished::Cancelled { generation: g }) if g == generation)
    );
    assert_eq!(inference.reserved_bytes(), 160);
    assert_eq!(handles.load(Ordering::SeqCst), 1);
    inference.remove().unwrap();
    assert_eq!(inference.state(), State::NotInstalled);
    assert_eq!(inference.reserved_bytes(), 0);
    assert_eq!(handles.load(Ordering::SeqCst), 0);
}

#[test]
fn cooperative_cancel_and_next_generation_reply() {
    let (mut inference, entered, release, handles) = setup(true);
    inference.verified(package()).unwrap();
    inference.load(200).unwrap();
    let (first, work) = inference.begin(request()).unwrap();
    let worker = thread::spawn(move || work.run());
    entered.recv().unwrap();
    assert_eq!(inference.cancel(first + 1), Err(Error::InvalidState));
    inference.cancel(first).unwrap();
    release.send(()).unwrap();
    worker.join().unwrap();
    assert!(
        matches!(inference.finish(), Some(Finished::Cancelled { generation }) if generation == first)
    );

    let (second, work) = inference.begin(request()).unwrap();
    assert!(second > first);
    let worker = thread::spawn(move || work.run());
    entered.recv().unwrap();
    release.send(()).unwrap();
    worker.join().unwrap();
    match inference.finish().unwrap() {
        Finished::Reply(reply) => {
            assert_eq!(reply.generation, second);
            assert_eq!(reply.package_digest, [42; 32]);
            assert_eq!(reply.output.text, "answer");
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(inference.evict_idle(Duration::ZERO).unwrap());
    assert_eq!(inference.state(), State::Verified);
    assert_eq!(inference.reserved_bytes(), 0);
    assert_eq!(handles.load(Ordering::SeqCst), 0);
    inference.load(200).unwrap();
    inference.unload().unwrap();
    assert_eq!(handles.load(Ordering::SeqCst), 0);
}

#[test]
fn invalid_limits_and_overflow_never_start_backend() {
    let (mut inference, _, _, handles) = setup(false);
    let mut bad = package();
    bad.memory.weights_resident = u64::MAX;
    assert_eq!(bad.memory.total(), None);
    inference.verified(bad).unwrap();
    assert_eq!(inference.load(u64::MAX), Err(Error::ResourceUnavailable));
    assert_eq!(inference.reserved_bytes(), 0);
    inference.remove().unwrap();
    inference.verified(package()).unwrap();
    inference.load(200).unwrap();

    let mut requests = Vec::new();
    assert_eq!(
        inference.capabilities(),
        Ok(Capabilities {
            context_tokens: 2048,
            output_tokens: MAX_OUTPUT_TOKENS,
            threads: MAX_THREADS,
        })
    );
    let mut r = request();
    r.context_tokens = 2049;
    requests.push(r);
    let mut r = request();
    r.prompt = "x".repeat(MAX_PROMPT_BYTES + 1);
    requests.push(r);
    let mut r = request();
    r.context_tokens = MAX_CONTEXT_TOKENS + 1;
    requests.push(r);
    let mut r = request();
    r.context_tokens = 0;
    requests.push(r);
    let mut r = request();
    r.output_tokens = MAX_OUTPUT_TOKENS + 1;
    requests.push(r);
    let mut r = request();
    r.output_tokens = r.context_tokens + 1;
    requests.push(r);
    let mut r = request();
    r.output_bytes = MAX_OUTPUT_BYTES + 1;
    requests.push(r);
    let mut r = request();
    r.tool_rounds = MAX_TOOL_ROUNDS + 1;
    requests.push(r);
    let mut r = request();
    r.threads = MAX_THREADS + 1;
    requests.push(r);
    let mut r = request();
    r.deadline = MAX_DEADLINE + Duration::from_nanos(1);
    requests.push(r);
    let mut r = request();
    r.deadline = Duration::ZERO;
    requests.push(r);
    for r in requests {
        assert!(matches!(inference.begin(r), Err(Error::InvalidLimits)));
        assert!(!inference.is_active());
    }
    inference.unload().unwrap();
    assert_eq!(handles.load(Ordering::SeqCst), 0);
}

#[test]
fn abandoned_work_returns_backend_and_unload_error_keeps_reservation() {
    let (mut inference, _, _, handles) = setup(false);
    inference.verified(package()).unwrap();
    inference.load(200).unwrap();
    let (_, work) = inference.begin(request()).unwrap();
    drop(work);
    assert!(matches!(inference.finish(), Some(Finished::Failed { .. })));
    inference.unload().unwrap();
    assert_eq!(handles.load(Ordering::SeqCst), 0);

    // Deliberately model an unload that cannot prove native resource release.
    let handles = Arc::new(AtomicUsize::new(0));
    let (entered, _) = mpsc::channel();
    let (_, release) = mpsc::channel();
    let mut inference = Inference::new(Backend {
        handle: None,
        handles: handles.clone(),
        entered,
        release,
        cooperative: false,
        output: "answer",
        fail_load: false,
        fail_unload: true,
    });
    inference.verified(package()).unwrap();
    inference.load(200).unwrap();
    assert_eq!(inference.remove(), Err(Error::Backend("unload failed")));
    assert_eq!(inference.state(), State::Failed);
    assert_eq!(inference.reserved_bytes(), 160);
    assert_eq!(handles.load(Ordering::SeqCst), 1);
}

#[test]
fn owner_drop_during_native_call_keeps_observable_lease_until_handle_drop() {
    let (mut inference, entered, release, handles) = setup(false);
    let account = inference.memory_account();
    inference.verified(package()).unwrap();
    inference.load(200).unwrap();
    let (_, work) = inference.begin(request()).unwrap();
    let worker = thread::spawn(move || work.run());
    entered.recv().unwrap();
    drop(inference);
    assert_eq!(account.reserved_bytes(), 160);
    assert_eq!(handles.load(Ordering::SeqCst), 1);
    release.send(()).unwrap();
    worker.join().unwrap();
    assert_eq!(handles.load(Ordering::SeqCst), 0);
    assert_eq!(account.reserved_bytes(), 0);
}

#[test]
fn expired_native_reply_is_suppressed_without_releasing_early() {
    let (mut inference, entered, release, handles) = setup(false);
    inference.verified(package()).unwrap();
    inference.load(200).unwrap();
    let mut r = request();
    r.deadline = Duration::from_secs(1);
    let (generation, work) = inference.begin(r).unwrap();
    let worker = thread::spawn(move || work.run());
    entered.recv().unwrap();
    // The test backend is deliberately still blocked beyond the deadline.
    let (_tx, rx) = mpsc::channel::<()>();
    assert!(matches!(
        rx.recv_timeout(Duration::from_millis(1100)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    assert_eq!(inference.remove(), Err(Error::Busy));
    assert_eq!(inference.reserved_bytes(), 160);
    assert_eq!(handles.load(Ordering::SeqCst), 1);
    release.send(()).unwrap();
    worker.join().unwrap();
    assert!(
        matches!(inference.finish(), Some(Finished::Cancelled { generation: g }) if g == generation)
    );
    inference.remove().unwrap();
    assert_eq!(handles.load(Ordering::SeqCst), 0);
    assert_eq!(inference.reserved_bytes(), 0);
}

#[test]
fn backend_exceeding_output_contract_is_not_delivered() {
    let (mut inference, entered, release, _) = setup(false);
    inference.verified(package()).unwrap();
    inference.load(200).unwrap();
    let mut r = request();
    r.output_bytes = 2;
    let (_, work) = inference.begin(r).unwrap();
    let worker = thread::spawn(move || work.run());
    entered.recv().unwrap();
    release.send(()).unwrap();
    worker.join().unwrap();
    assert!(matches!(
        inference.finish(),
        Some(Finished::Failed {
            error: Error::BackendContract,
            ..
        })
    ));
    inference.unload().unwrap();
}

#[test]
fn failed_partial_load_retains_reservation_until_cleaned() {
    let handles = Arc::new(AtomicUsize::new(0));
    let (entered, _) = mpsc::channel();
    let (_, release) = mpsc::channel();
    let mut inference = Inference::new(Backend {
        handle: None,
        handles: handles.clone(),
        entered,
        release,
        cooperative: false,
        output: "answer",
        fail_load: true,
        fail_unload: false,
    });
    inference.verified(package()).unwrap();
    assert_eq!(inference.load(200), Err(Error::Backend("load failed")));
    assert_eq!(inference.state(), State::Failed);
    assert_eq!(inference.reserved_bytes(), 160);
    assert_eq!(handles.load(Ordering::SeqCst), 1);
    assert_eq!(inference.load(200), Err(Error::InvalidState));
    inference.unload().unwrap();
    assert_eq!(inference.state(), State::Verified);
    assert_eq!(inference.reserved_bytes(), 0);
    assert_eq!(handles.load(Ordering::SeqCst), 0);
}
