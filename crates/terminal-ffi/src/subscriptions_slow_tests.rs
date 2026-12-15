// C07 / round 12: native Rust, UniFFI 0.29.4, offline locked workspace.
use super::*;
use crate::admission::{Admission, LoadClassV1};
use crate::{ObservationV1, PointV2};
use std::mem::size_of;

fn wait_for(mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !predicate() {
        assert!(Instant::now() < deadline, "executor did not progress");
        thread::sleep(Duration::from_millis(1));
    }
}

fn ready(handle: &Arc<ReviewSubscriptionV1>, generation: u64) -> ReviewJobV1 {
    let bars = terminal_application::fixture::daily(generation as u32, 260)
        .into_iter()
        .map(BarV2::from)
        .collect();
    let job = handle
        .clone()
        .submit(generation, "h1".into(), bars, vec![9, 21, 50])
        .unwrap();
    wait_for(|| {
        matches!(
            handle.state.lock().unwrap().as_ref().unwrap().current.as_ref(),
            Some((current, Outcome::Ready { .. })) if *current == job
        )
    });
    job
}

fn retained_bytes(series: &VecDeque<ReviewedSeriesV1>) -> usize {
    series.capacity() * size_of::<ReviewedSeriesV1>()
        + series
            .iter()
            .map(|s| {
                s.timeframe.capacity()
                    + s.points.capacity() * size_of::<PointV2>()
                    + s.points
                        .iter()
                        .map(|p| {
                            p.bar.date.capacity() + p.ema.capacity() * size_of::<Option<f64>>()
                        })
                        .sum::<usize>()
                    + s.brief
                        .as_ref()
                        .map_or(0, |b| b.events.capacity() * size_of::<ObservationV1>())
            })
            .sum::<usize>()
}

#[test]
fn shared_cadence_survives_churn_and_drains_without_delay() {
    let pool = Pool::new();
    let now = Instant::now();
    let mut previous = None;
    for generation in 0..8 {
        let handle = pool.subscribe().unwrap();
        let job = handle
            .clone()
            .submit(generation, "h1".into(), Vec::new(), vec![21])
            .unwrap();
        pool.queue.jobs.lock().unwrap().pop_front().unwrap().run();
        let at = now + PUBLICATION_INTERVAL * generation as u32;
        if generation > 0 {
            assert_eq!(
                handle
                    .next_batch_at(job, 1, at - Duration::from_nanos(1))
                    .update,
                ReviewUpdateV1::Pending
            );
        }
        assert!(matches!(
            handle.next_batch_at(job, 1, at).update,
            ReviewUpdateV1::Batch { has_more: true, .. }
        ));
        assert!(matches!(
            handle.next_batch_at(job, 1, at).update,
            ReviewUpdateV1::Batch { has_more: true, .. }
        ));
        assert!(matches!(
            handle.next_batch_at(job, 1, at).update,
            ReviewUpdateV1::Batch {
                has_more: false,
                ..
            }
        ));
        if let Some(last) = previous {
            assert_eq!(at - last, PUBLICATION_INTERVAL);
        }
        previous = Some(at);
        handle.stop();
    }
    assert!(pool.publication.state.lock().unwrap().waiting.is_empty());
}

#[test]
fn fair_waiters_and_idle_removal_are_bounded() {
    let limiter = Publication::default();
    let t = Instant::now();
    assert!(limiter.acquire(1, t));
    assert!(!limiter.acquire(2, t));
    assert!(!limiter.acquire(3, t));
    assert!(!limiter.acquire(3, t + PUBLICATION_INTERVAL));
    assert!(limiter.acquire(2, t + PUBLICATION_INTERVAL));
    assert!(limiter.acquire(3, t + PUBLICATION_INTERVAL * 2));
    assert!(!limiter.acquire(4, t + PUBLICATION_INTERVAL * 2));
    assert!(!limiter.acquire(5, t + PUBLICATION_INTERVAL * 2));
    assert!(limiter.acquire(5, t + PUBLICATION_INTERVAL * 2 + PUBLICATION_WAITER_IDLE));
    assert!(limiter.state.lock().unwrap().waiting.is_empty());
}

#[test]
fn continuously_polling_readers_all_progress_within_handle_limit() {
    let limiter = Publication::default();
    let t = Instant::now();
    assert!(limiter.acquire(100, t));
    for id in 0..MAX_SUBSCRIPTIONS as u64 {
        assert!(!limiter.acquire(id, t));
    }
    for served in 0..MAX_SUBSCRIPTIONS as u64 {
        let at = t + PUBLICATION_INTERVAL * (served as u32 + 1);
        // All active readers keep polling: later readers cannot overtake the head.
        for id in (served + 1)..MAX_SUBSCRIPTIONS as u64 {
            assert!(!limiter.acquire(id, at));
        }
        assert!(limiter.acquire(served, at));
    }
    assert!(limiter.state.lock().unwrap().waiting.is_empty());
}

#[test]
fn partial_snapshot_expires_without_reader_and_cancel_removes_waiter() {
    let pool = Pool::with_ttl(Duration::from_millis(300));
    assert!(pool.start_threads());
    let handle = pool.subscribe().unwrap();
    let job = ready(&handle, 1);
    assert!(matches!(
        handle.next_batch(job, 1).update,
        ReviewUpdateV1::Batch { has_more: true, .. }
    ));
    let published = {
        let state = handle.state.lock().unwrap();
        let Some((
            _,
            Outcome::Ready {
                published, series, ..
            },
        )) = &state.as_ref().unwrap().current
        else {
            panic!("missing remainder")
        };
        assert_eq!(series.len(), 2);
        *published
    };
    wait_for(|| {
        matches!(
            handle
                .state
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .current
                .as_ref(),
            Some((_, Outcome::Consumed))
        )
    });
    assert!(published.elapsed() >= pool.snapshot_ttl);
    println!(
        "FFI-SLOW partial snapshot reaper release age {:?}",
        published.elapsed()
    );
    assert_eq!(handle.next_batch(job, 1).update, ReviewUpdateV1::Consumed);

    let now = Instant::now();
    assert!(pool.publication.acquire(u64::MAX, now));
    let next = ready(&handle, 2);
    assert_eq!(
        handle.next_batch_at(next, 1, now).update,
        ReviewUpdateV1::Pending
    );
    assert_eq!(pool.publication.state.lock().unwrap().waiting.len(), 1);
    handle.cancel(next);
    assert!(pool.publication.state.lock().unwrap().waiting.is_empty());
    assert_eq!(handle.next_batch(next, 1).update, ReviewUpdateV1::Cancelled);
}

#[test]
fn shutdown_releases_queue_and_terminates_waiters() {
    let pool = Pool::new();
    let handle = pool.subscribe().unwrap();
    let admission = Admission::new();
    let ticket = admission
        .request(LoadClassV1::Study, "review".into())
        .unwrap();
    assert!(ticket.admitted());
    let job = handle
        .clone()
        .submit_admitted(1, "h1".into(), Vec::new(), vec![21], ticket.clone())
        .unwrap();
    assert_eq!(admission.memory_used(), 48 * 1024 * 1024);
    assert_eq!(pool.queue.jobs.lock().unwrap().len(), 1);
    assert!(!ticket.finish(false));
    assert_eq!(admission.memory_used(), 48 * 1024 * 1024);
    let release_start = Instant::now();
    pool.queue.shutdown();
    assert!(pool.queue.jobs.lock().unwrap().is_empty());
    assert_eq!(admission.memory_used(), 0);
    println!(
        "FFI-SLOW queued retired reservation release {:?}, 50331648 bytes",
        release_start.elapsed()
    );
    assert_eq!(
        handle.clone().submit(2, "h1".into(), Vec::new(), vec![21]),
        Err(ReviewSubscriptionErrorV1::Stopped)
    );
    handle.cancel(job);
    let queue = pool.queue.clone();
    let worker = thread::spawn(move || queue.run());
    worker.join().unwrap();
    let reaper = pool.reaper.clone();
    let thread_reaper = reaper.clone();
    let worker = thread::spawn(move || thread_reaper.run());
    reaper.shutdown();
    worker.join().unwrap();
}

#[test]
fn real_executor_churn_profile() {
    const COUNT: u64 = 8;
    let pool = Pool::with_ttl(Duration::from_secs(10));
    assert!(pool.start_threads());
    let started = Instant::now();
    let mut times = Vec::new();
    let mut peak = 0;
    let mut batches = 0;
    let mut release_max = Duration::ZERO;
    for generation in 0..COUNT {
        // Android ReviewBridge creates a fresh subscription for each query.
        let handle = pool.subscribe().unwrap();
        let job = ready(&handle, generation);
        let bytes = {
            let state = handle.state.lock().unwrap();
            let Some((_, Outcome::Ready { series, .. })) = &state.as_ref().unwrap().current else {
                panic!("missing snapshot")
            };
            assert_eq!(series.len(), 3);
            retained_bytes(series)
        };
        peak = peak.max(bytes);
        let first = loop {
            match handle.next_batch(job, 1).update {
                ReviewUpdateV1::Pending => thread::sleep(Duration::from_millis(1)),
                ReviewUpdateV1::Batch { has_more: true, .. } => break Instant::now(),
                other => panic!("unexpected update {other:?}"),
            }
            assert!(started.elapsed() < Duration::from_secs(10));
        };
        times.push(first);
        batches += 1;
        if generation % 2 == 0 {
            for more in [true, false] {
                assert!(
                    matches!(handle.next_batch(job, 1).update, ReviewUpdateV1::Batch { has_more, .. } if has_more == more)
                );
                batches += 1;
            }
        } else {
            let state = handle.state.lock().unwrap();
            let Some((_, Outcome::Ready { series, .. })) = &state.as_ref().unwrap().current else {
                panic!("partially consumed snapshot missing")
            };
            assert_eq!(series.len(), 2);
        }
        let release_start = Instant::now();
        handle.stop();
        assert!(handle.state.lock().unwrap().is_none());
        assert!(pool.reaper.state.lock().unwrap().entries.is_empty());
        release_max = release_max.max(release_start.elapsed());
    }
    for pair in times.windows(2) {
        // Observed timestamps are after return; scheduling can delay either caller.
        assert!(pair[1] > pair[0]);
    }
    let span = times.last().unwrap().duration_since(times[0]);
    println!("FFI-SLOW native churn: {COUNT} snapshots, {batches} batches, retained DTO capacity peak {peak} bytes, elapsed {:?}, first-batch span {span:?}, throughput {:.2} snapshots/s, max stop release {release_max:?}; excludes allocator overhead, inputs, serialization and Kotlin", started.elapsed(), (COUNT - 1) as f64 / span.as_secs_f64());
    assert_eq!(batches, COUNT * 2);
    assert!(peak > 0);
    assert_eq!(pool.subscriptions.load(Ordering::Relaxed), 0);
}

#[test]
fn generated_uniffi_buffer_sizes_for_real_batches() {
    let pool = Pool::new();
    assert!(pool.start_threads());
    for batch_limit in [1, MAX_BATCH_SERIES] {
        let handle = pool.subscribe().unwrap();
        let job = ready(&handle, u64::from(batch_limit));
        let mut lengths = Vec::new();
        let mut capacities = Vec::new();
        let mut points = 0;
        let mut series_count = 0;
        let mut lowering = Duration::ZERO;
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let batch = loop {
                let batch = handle.next_batch(job, batch_limit);
                if matches!(
                    batch.update,
                    ReviewUpdateV1::Pending | ReviewUpdateV1::Running
                ) {
                    assert!(Instant::now() < deadline, "batch publication timed out");
                    thread::sleep(Duration::from_millis(1));
                } else {
                    break batch;
                }
            };
            assert_eq!(batch.job, Some(job));
            let ReviewUpdateV1::Batch { series, has_more } = &batch.update else {
                panic!("unexpected batch {:?}", batch.update);
            };
            let has_more = *has_more;
            series_count += series.len();
            points += series.iter().map(|s| s.points.len()).sum::<usize>();
            let start = Instant::now();
            let buffer = <ReviewBatchV1 as uniffi::FfiConverter<crate::UniFfiTag>>::lower(batch);
            lowering += start.elapsed();
            lengths.push(buffer.len());
            capacities.push(buffer.capacity());
            // try_lift consumes and frees the genuine UniFFI RustBuffer.
            let decoded =
                <ReviewBatchV1 as uniffi::FfiConverter<crate::UniFfiTag>>::try_lift(buffer)
                    .unwrap();
            assert_eq!(decoded.job, Some(job));
            assert!(matches!(decoded.update, ReviewUpdateV1::Batch { .. }));
            if !has_more {
                break;
            }
        }
        assert_eq!(series_count, 3);
        assert!(points > 0);
        assert_eq!(lengths.len(), if batch_limit == 1 { 3 } else { 1 });
        assert!(lengths
            .iter()
            .zip(&capacities)
            .all(|(l, c)| *l > 0 && l <= c));
        println!(
            "FFI-SLOW UniFFI ReviewBatchV1 max_series={batch_limit}, series={series_count}, points={points}, encoded_bytes={lengths:?}, buffer_capacities={capacities:?}, lowering={lowering:?}; excludes DTO, allocator overhead and Kotlin"
        );
        handle.stop();
    }
}
