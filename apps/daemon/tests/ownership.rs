//! AT-39: the embedded and headless runtimes contend for one real SQLite file.
use std::{
    collections::hash_map::RandomState,
    fs::{self, File},
    hash::BuildHasher,
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use terminal_application::{
    fixture,
    journal::JournalError,
    snapshot::{AnalysisQueries, AnalysisSubscriptions, Binding, Delivery, Quality, Snapshot},
};
use terminal_runtime::{ClosedBar, Profile, Runtime, BATCH};
use terminal_storage::SqliteJournal;

const WAIT: Duration = Duration::from_secs(12);
const REQUEST: Duration = Duration::from_secs(3);
const POLL: Duration = Duration::from_millis(10);
const SEED: usize = 260;
const TOKEN_ENV: &str = "TERMINAL_READ_TOKEN";
const MAX_LOG: usize = terminal_protocol::MAX_RESPONSE + 4096;

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let suffix = RandomState::new().hash_one("terminal-at39");
        let path = std::env::temp_dir().join(format!(
            "terminal-at39-{}-{suffix:016x}",
            std::process::id()
        ));
        fs::create_dir(&path).expect("create isolated ownership test directory");
        let scratch = Self(path);
        fs::create_dir(scratch.0.join("alias")).expect("create equivalent path component");
        scratch
    }

    fn store(&self) -> PathBuf {
        self.0.join("journal.sqlite")
    }

    fn equivalent_store(&self) -> PathBuf {
        let alias = self.0.join("alias").join("..").join("journal.sqlite");
        assert_ne!(alias, self.store());
        assert_eq!(
            alias.canonicalize().unwrap(),
            self.store().canonicalize().unwrap()
        );
        alias
    }

    fn finish(self) {
        fs::remove_dir_all(&self.0).expect("remove ownership test database and process logs");
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Daemon {
    child: Child,
    stdout: PathBuf,
    stderr: PathBuf,
}

impl Daemon {
    fn start(dir: &Scratch, label: &str, store: &Path, token: Option<&str>) -> Self {
        let stdout = dir.0.join(format!("{label}.stdout"));
        let stderr = dir.0.join(format!("{label}.stderr"));
        let mut command = Command::new(env!("CARGO_BIN_EXE_terminal-daemon"));
        command.arg("--store").arg(store).env_remove(TOKEN_ENV);
        if let Some(token) = token {
            command
                .args(["--serve", "0", "--demo-tick-ms", "80"])
                .env(TOKEN_ENV, token);
        }
        let child = command
            .stdin(Stdio::null())
            .stdout(File::create(&stdout).unwrap())
            .stderr(File::create(&stderr).unwrap())
            .spawn()
            .expect("launch real terminal-daemon");
        Self {
            child,
            stdout,
            stderr,
        }
    }

    fn wait(&mut self) -> ExitStatus {
        until("daemon exit", || {
            self.child.try_wait().expect("poll daemon")
        })
    }

    fn address(&mut self) -> SocketAddr {
        until("daemon bind marker", || {
            let stderr = String::from_utf8(log(&self.stderr)).expect("daemon stderr is UTF-8");
            if let Some(status) = self.child.try_wait().expect("poll daemon startup") {
                panic!("daemon exited during startup: {status}: {stderr}");
            }
            stderr
                .split_inclusive('\n')
                .filter_map(|line| line.strip_suffix('\n'))
                .find_map(|line| line.strip_prefix("Terminal read endpoint: http://"))
                .map(|address| {
                    address
                        .trim()
                        .parse()
                        .expect("parse bound loopback address")
                })
        })
    }

    fn crash(&mut self) {
        assert!(
            self.child.try_wait().unwrap().is_none(),
            "incumbent daemon exited early"
        );
        self.child.kill().expect("terminate incumbent daemon");
        assert!(!self.wait().success());
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            let _ = self.child.kill();
            let deadline = Instant::now() + REQUEST;
            while Instant::now() < deadline {
                if !matches!(self.child.try_wait(), Ok(None)) {
                    break;
                }
                thread::sleep(POLL);
            }
        }
    }
}

fn until<T>(what: &str, mut attempt: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(value) = attempt() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(POLL);
    }
}

fn log(path: &Path) -> Vec<u8> {
    let mut bytes = Vec::new();
    File::open(path)
        .unwrap()
        .take((MAX_LOG + 1) as u64)
        .read_to_end(&mut bytes)
        .unwrap();
    assert!(bytes.len() <= MAX_LOG, "unexpectedly large daemon output");
    bytes
}

fn demo_profile() -> Profile {
    let instance = terminal_config::resolve_json(include_str!("../../../instances/default.json"))
        .unwrap()
        .into_iter()
        .find(|instance| instance.id == "main")
        .unwrap();
    assert!(instance.frames.iter().any(|frame| frame == "d1"));
    Profile {
        binding: Binding {
            namespace: "demo".into(),
            instance: instance.id,
            instrument: instance.instrument,
            series: "fixture.daily.v1:1".into(),
            timeframe: "d1".into(),
        },
        revision: instance.revision,
        periods: instance.periods,
        quality: Quality::Demo,
        budget: 64 * 1024 * 1024,
    }
}

fn embedded(store: &Path) -> Runtime<SqliteJournal> {
    Runtime::open(SqliteJournal::open(store).unwrap(), demo_profile()).unwrap()
}

fn demo_bars(count: usize) -> Vec<ClosedBar> {
    fixture::daily(1, count)
        .into_iter()
        .enumerate()
        .map(|(index, timed)| ClosedBar {
            bar: timed.bar,
            revision: 1,
            available_at: 1_704_153_600 + index as i64 * 86_400,
        })
        .collect()
}

fn remote(address: SocketAddr, token: &str) -> Snapshot {
    let deadline = Instant::now() + REQUEST;
    let mut socket = TcpStream::connect_timeout(&address, REQUEST).expect("connect to daemon");
    socket.set_write_timeout(Some(REQUEST)).unwrap();
    write!(socket, "GET /v1/snapshot HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n").unwrap();
    let mut reply = Vec::new();
    let mut page = [0; 4096];
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "timed out reading daemon snapshot");
        socket.set_read_timeout(Some(remaining)).unwrap();
        let count = socket.read(&mut page).expect("read daemon snapshot");
        if count == 0 {
            break;
        }
        reply.extend_from_slice(&page[..count]);
        assert!(reply.len() <= MAX_LOG);
    }
    assert!(
        reply.starts_with(b"HTTP/1.1 200 "),
        "snapshot request failed"
    );
    let end = reply
        .windows(4)
        .position(|bytes| bytes == b"\r\n\r\n")
        .unwrap();
    terminal_protocol::decode(&reply[end + 4..]).expect("decode reconnected client's snapshot")
}

#[test]
fn embedded_owner_rejects_daemon_then_hands_off_its_commit() {
    let dir = Scratch::new();
    let store = dir.store();
    let mut owner = embedded(&store);
    let bars = demo_bars(SEED + 1);
    for batch in bars[..SEED].chunks(BATCH) {
        assert_eq!(owner.ingest(batch).unwrap(), batch.len());
    }
    let before = owner.reader().snapshot().unwrap(); // Client handle is dropped.

    let alias = dir.equivalent_store();
    let mut rejected = Daemon::start(&dir, "rejected", &alias, None);
    assert!(!rejected.wait().success());
    assert!(
        log(&rejected.stdout).is_empty(),
        "rejected writer published a snapshot"
    );
    let stderr = String::from_utf8(log(&rejected.stderr)).unwrap();
    assert!(stderr.contains("StoreBusy"), "expected StoreBusy: {stderr}");

    assert_eq!(owner.ingest(&bars[SEED..]).unwrap(), 1);
    let reader = owner.reader();
    let committed = reader.snapshot().unwrap();
    assert_eq!(committed.seq, before.seq + 1);
    assert_eq!(committed.close, bars[SEED].bar.close);
    drop(owner);
    assert!(
        reader.snapshot().is_none(),
        "stale embedded reader still looks live"
    );

    let mut takeover = Daemon::start(&dir, "takeover", &alias, None);
    assert!(
        takeover.wait().success(),
        "{}",
        String::from_utf8_lossy(&log(&takeover.stderr))
    );
    assert_eq!(
        terminal_protocol::decode(&log(&takeover.stdout)).unwrap(),
        *committed
    );
    drop(takeover);
    drop(rejected);
    dir.finish();
}

#[test]
fn daemon_owner_rejects_embedded_then_embedded_recovers_after_takeover() {
    let dir = Scratch::new();
    let store = dir.store();
    let random = RandomState::new();
    let token = format!(
        "{:016x}{:016x}",
        random.hash_one("first"),
        random.hash_one("second")
    );
    let mut owner = Daemon::start(&dir, "owner", &store, Some(&token));
    let address = owner.address();
    assert!(address.ip().is_loopback());
    let before = remote(address, &token); // The client's TCP connection is now closed.
    let profile = demo_profile();
    assert_eq!(before.binding, profile.binding);
    assert_eq!(before.quality, profile.quality);
    assert_eq!(before.config_revision, profile.revision);

    let alias = dir.equivalent_store();
    let (send, receive) = mpsc::channel();
    let contender = thread::spawn(move || {
        let opened =
            SqliteJournal::open(alias).map(|journal| Runtime::open(journal, profile).map(drop));
        let _ = send.send(opened);
    });
    let attempt = receive
        .recv_timeout(WAIT)
        .expect("embedded competitor must not block");
    contender.join().expect("join embedded contender");
    assert!(
        matches!(attempt, Err(JournalError::StoreBusy)),
        "expected StoreBusy: {attempt:?}"
    );

    let reconnected = remote(address, &token);
    assert!(reconnected.seq >= before.seq);
    let committed = until("new commit on the reconnected daemon client", || {
        let current = remote(address, &token);
        (current.seq > reconnected.seq).then_some(current)
    });
    owner.crash();

    let mut takeover = embedded(&store);
    assert_eq!(
        takeover.historical(committed.seq).unwrap(),
        Some(committed.clone())
    );
    let recovered = takeover.snapshot().unwrap();
    assert!(
        recovered.seq >= committed.seq,
        "lost a commit in the handoff"
    );
    assert_eq!(recovered.binding, committed.binding);
    let mut reader = takeover.subscribe().unwrap();
    assert!(matches!(reader.poll().unwrap(), Delivery::Resync(snapshot) if snapshot == recovered));
    let index = takeover.bar_count();
    let bars = demo_bars(index + 1);
    assert_eq!(takeover.ingest(&bars[index..]).unwrap(), 1);
    assert!(matches!(reader.poll().unwrap(), Delivery::Next(snapshot)
        if snapshot.seq == recovered.seq + 1 && snapshot.as_of == bars[index].bar.date));
    drop(takeover);
    drop(owner);
    dir.finish();
}
