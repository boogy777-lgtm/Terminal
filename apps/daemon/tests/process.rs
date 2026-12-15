//! Round 8 process contracts: `cargo test -p terminal-daemon --test process`.
use std::collections::hash_map::RandomState;
use std::fs;
use std::hash::BuildHasher;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};
use terminal_application::{
    analyze_v2, fixture,
    snapshot::{Quality, Snapshot},
};
use terminal_domain::multiscale::{TimedBar, MAX_INPUT_BARS};
use terminal_protocol::{alerts, decode, ProtocolError, MAX_RESPONSE};

const PROCESS_TIMEOUT: Duration = Duration::from_secs(15);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const DEMO_TICK_MS: u64 = 100;
const CLIENT_FREE_TICKS: u32 = 30;
const START_BARS: usize = 260;
const DEFAULT_PERIODS: &[i32] = &[9, 21, 50, 100, 200];
const TOKEN_ENV: &str = "TERMINAL_READ_TOKEN";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let suffix = RandomState::new().hash_one("terminal-daemon-test");
        let path = std::env::temp_dir().join(format!(
            "terminal-daemon-test-{}-{suffix:016x}",
            std::process::id()
        ));
        fs::create_dir(&path).expect("create isolated daemon test directory");
        Self(path)
    }

    fn store(&self) -> PathBuf {
        self.0.join("journal.sqlite")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn daemon(store: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_terminal-daemon"));
    command
        .arg("--store")
        .arg(store)
        .env_remove(TOKEN_ENV)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

type Pipe = Receiver<io::Result<Vec<u8>>>;

fn drain(reader: impl Read + Send + 'static) -> Pipe {
    let (send, receive) = mpsc::sync_channel(16);
    thread::spawn(move || {
        let mut reader = BufReader::new(reader);
        loop {
            let mut line = Vec::new();
            let result = reader
                .by_ref()
                .take((MAX_RESPONSE + 2) as u64)
                .read_until(b'\n', &mut line);
            match result {
                Ok(0) => break,
                Ok(n) if n <= MAX_RESPONSE + 1 => {
                    if send.try_send(Ok(line)).is_err() {
                        break;
                    }
                }
                Ok(_) => {
                    let _ = send.try_send(Err(io::Error::other("daemon output line too large")));
                    break;
                }
                Err(error) => {
                    let _ = send.try_send(Err(error));
                    break;
                }
            }
        }
    });
    receive
}

fn remaining(deadline: Instant) -> Duration {
    let time = deadline.saturating_duration_since(Instant::now());
    assert!(!time.is_zero(), "daemon test deadline expired");
    time
}

fn collect(pipe: &Pipe, deadline: Instant) -> Vec<u8> {
    let mut bytes = Vec::new();
    loop {
        match pipe.recv_timeout(remaining(deadline)) {
            Ok(line) => {
                bytes.extend(line.expect("read daemon output"));
                assert!(bytes.len() <= MAX_RESPONSE + 1, "excess daemon output");
            }
            Err(RecvTimeoutError::Disconnected) => return bytes,
            Err(RecvTimeoutError::Timeout) => panic!("daemon did not close its output pipe"),
        }
    }
}

struct Daemon {
    child: ChildGuard,
    stdout: Pipe,
    stderr: Pipe,
}

impl Daemon {
    fn spawn(command: &mut Command) -> Self {
        let mut child = ChildGuard(command.spawn().expect("launch compiled terminal-daemon"));
        let stdout = drain(child.0.stdout.take().expect("piped stdout"));
        let stderr = drain(child.0.stderr.take().expect("piped stderr"));
        Self {
            child,
            stdout,
            stderr,
        }
    }

    fn complete(mut self) -> Output {
        let deadline = Instant::now() + PROCESS_TIMEOUT;
        let stdout = collect(&self.stdout, deadline);
        let stderr = collect(&self.stderr, deadline);
        let status = loop {
            if let Some(status) = self.child.0.try_wait().expect("reap daemon") {
                break status;
            }
            // Both pipes have closed; allow the OS to finish process exit.
            thread::sleep(remaining(deadline).min(Duration::from_millis(10)));
        };
        Output {
            status,
            stdout,
            stderr,
        }
    }

    fn crash(mut self) {
        assert!(
            self.child
                .0
                .try_wait()
                .expect("check daemon status")
                .is_none(),
            "daemon exited before forced kill"
        );
        self.child.0.kill().expect("force-kill running daemon");
        assert!(!self.child.0.wait().expect("reap killed daemon").success());
    }
}

fn snapshot(output: Output) -> Snapshot {
    assert!(
        output.status.success(),
        "daemon failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    decode(&output.stdout).expect("decode CLI snapshot")
}

fn failure(output: Output, diagnostic: &str) {
    assert!(!output.status.success(), "daemon unexpectedly succeeded");
    assert!(output.stdout.is_empty(), "failed CLI emitted a snapshot");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(diagnostic),
        "expected {diagnostic}: {stderr}"
    );
}

fn serve(store: &Path, token: &str, tick: bool) -> (Daemon, SocketAddrV4, Snapshot) {
    let mut command = daemon(store);
    command.args(["--serve", "0"]).env(TOKEN_ENV, token);
    if tick {
        command.args(["--demo-tick-ms", &DEMO_TICK_MS.to_string()]);
    }
    let child = Daemon::spawn(&mut command);
    let deadline = Instant::now() + PROCESS_TIMEOUT;
    let startup = child
        .stdout
        .recv_timeout(remaining(deadline))
        .expect("receive startup snapshot from stdout")
        .expect("read startup snapshot");
    let startup = decode(&startup).expect("decode startup snapshot");
    let address = loop {
        let line = child
            .stderr
            .recv_timeout(remaining(deadline))
            .expect("receive bound port from daemon stderr")
            .expect("read daemon stderr");
        let text = std::str::from_utf8(&line).expect("daemon stderr is UTF-8");
        if let Some(address) = text.trim().strip_prefix("Terminal read endpoint: http://") {
            break address
                .parse::<SocketAddrV4>()
                .expect("parse listen address");
        }
    };
    assert_eq!(*address.ip(), Ipv4Addr::LOCALHOST);
    assert_ne!(address.port(), 0, "daemon did not report its assigned port");
    (child, address, startup)
}

fn get(address: SocketAddrV4, token: &str, path: &str) -> (u16, Vec<u8>) {
    let deadline = Instant::now() + REQUEST_TIMEOUT;
    let mut socket = TcpStream::connect_timeout(&address.into(), remaining(deadline))
        .expect("connect to daemon's loopback endpoint");
    socket.set_write_timeout(Some(remaining(deadline))).unwrap();
    write!(
        socket,
        "GET {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    )
    .expect("send daemon snapshot request");
    let mut reply = Vec::new();
    let mut buffer = [0; 4096];
    loop {
        socket.set_read_timeout(Some(remaining(deadline))).unwrap();
        let count = socket.read(&mut buffer).expect("read HTTP response");
        if count == 0 {
            break;
        }
        reply.extend_from_slice(&buffer[..count]);
        assert!(reply.len() <= MAX_RESPONSE + 4096, "oversize HTTP response");
    }
    let headers_end = reply
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("HTTP header terminator");
    let status = std::str::from_utf8(&reply[..headers_end])
        .expect("HTTP headers are UTF-8")
        .split_ascii_whitespace()
        .nth(1)
        .expect("HTTP response status")
        .parse()
        .expect("numeric HTTP status");
    (status, reply.split_off(headers_end + 4))
}

fn remote_snapshot(address: SocketAddrV4, token: &str) -> Snapshot {
    let (status, body) = get(address, token, "/v1/snapshot");
    assert_eq!(status, 200, "authorized snapshot request");
    decode(&body).expect("decode HTTP snapshot")
}

fn remote_alerts(address: SocketAddrV4, token: &str) -> (Snapshot, alerts::PendingAlerts) {
    let deadline = Instant::now() + REQUEST_TIMEOUT;
    loop {
        let snapshot = remote_snapshot(address, token);
        let (status, body) = get(address, token, "/v1/alerts");
        assert_eq!(status, 200, "authorized alerts request");
        match alerts::decode(&body, &snapshot) {
            Ok(page) => return (snapshot, page),
            Err(ProtocolError::Invalid("snapshot_id")) => {
                remaining(deadline);
            }
            Err(error) => panic!("decode HTTP alerts: {error:?}"),
        }
    }
}

fn verify_calculation(snapshot: &Snapshot, bars: &[TimedBar], periods: &[i32]) {
    let analyzed = analyze_v2("d1", bars, periods).expect("application fixture replay");
    let latest = analyzed[0].points.last().expect("nonempty fixture");
    assert_eq!(snapshot.as_of, latest.bar.bar.date);
    assert_eq!(snapshot.close, latest.bar.bar.close);
    assert_eq!(
        snapshot.ema,
        periods
            .iter()
            .copied()
            .zip(latest.ema.iter().copied())
            .collect::<Vec<_>>(),
        "daemon EMA values diverged from application replay"
    );
}

fn verify_demo(snapshot: &Snapshot) {
    let count = usize::try_from(snapshot.seq).expect("demo bar count fits usize");
    assert!((START_BARS..=MAX_INPUT_BARS).contains(&count));
    assert_eq!(snapshot.quality, Quality::Demo);
    assert_eq!(snapshot.binding.namespace, "demo");
    assert_eq!(snapshot.binding.series, "fixture.daily.v1:1");
    assert_eq!(snapshot.config_revision, 1);
    assert_eq!(
        snapshot.available_at,
        1_704_153_600 + (count as i64 - 1) * 86_400
    );
    verify_calculation(snapshot, &fixture::daily(1, count), DEFAULT_PERIODS);
}

#[test]
fn independent_daemon_authenticates_progresses_rejects_an_owner_and_recovers() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let entropy = RandomState::new();
    let token = format!(
        "{:016x}{:016x}",
        entropy.hash_one("first"),
        entropy.hash_one("second")
    );
    let wrong = format!("z{}", &token[1..]);
    let (live, address, startup) = serve(&store, &token, true);
    assert_eq!(startup.seq, START_BARS as u64);
    verify_demo(&startup);
    for path in ["/v1/snapshot", "/v1/alerts"] {
        let (denied, body) = get(address, &wrong, path);
        assert_eq!(denied, 401, "wrong bearer token for {path}");
        assert!(body.is_empty(), "unauthorized request disclosed {path}");
    }
    let (connected, initial_alerts) = remote_alerts(address, &token);
    assert!(connected.seq >= startup.seq);
    verify_demo(&connected);
    assert!(initial_alerts.alerts.is_empty(), "expected no prior alerts");

    // This is a fixed-duration headless experiment, not an observation retry.
    // Thirty configured tick intervals cover the known early fixture crossing.
    // No HTTP client is opened during the window or before the forced crash.
    let client_free_until =
        Instant::now() + Duration::from_millis(DEMO_TICK_MS) * CLIENT_FREE_TICKS;
    let second = Daemon::spawn(&mut daemon(&store)).complete();
    failure(second, "StoreBusy");
    thread::sleep(client_free_until.saturating_duration_since(Instant::now()));
    live.crash();

    // Reopen without a ticker before inspecting either projection.
    let (reopened, address, recovered) = serve(&store, &token, false);
    assert!(
        recovered.seq > connected.seq,
        "observer disconnect halted headless progress: {} -> {}",
        connected.seq,
        recovered.seq
    );
    verify_demo(&recovered);
    assert_eq!(recovered.binding, connected.binding);
    let (alert_snapshot, pending) = remote_alerts(address, &token);
    assert_eq!(alert_snapshot, recovered);
    let alert = pending
        .alerts
        .iter()
        .find(|alert| alert.cursor > connected.seq)
        .expect("a new clientless crossing must be pending");
    let alert_index = usize::try_from(alert.cursor - 1).expect("fixture cursor fits usize");
    assert_eq!(
        alert.date,
        fixture::daily(1, alert_index + 1)[alert_index].bar.date
    );
    assert!(matches!(alert.kind.as_str(), "EMA21_DOWN" | "EMA21_UP"));
    assert_eq!(alert.instrument, recovered.binding.instrument);
    assert!(!alert.id.is_empty());
    assert!(alert.detected_at > 0);

    // A second forced crash proves the entire authenticated pending page and
    // snapshot are immutable across another restart without a ticker.
    reopened.crash();
    let (reopened, address, recovered_again) = serve(&store, &token, false);
    assert!(
        recovered_again == recovered,
        "second restart changed the recovered snapshot"
    );
    let (alert_snapshot, pending_again) = remote_alerts(address, &token);
    assert_eq!(alert_snapshot, recovered);
    assert_eq!(pending_again, pending, "restart changed the pending page");
    drop(reopened);
    fs::remove_dir_all(&scratch.0).expect("all daemon store handles must be closed");
}

#[test]
fn cli_summary_uses_a_separate_destination_and_preserves_the_sqlite_projection() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let path = scratch.0.join("recovery.json");
    let base = snapshot(Daemon::spawn(&mut daemon(&store)).complete());
    let export = |to: &Path, after: &str| {
        Daemon::spawn(
            daemon(&store)
                .arg("--recovery-report")
                .arg(to)
                .args(["--recovery-after", after]),
        )
        .complete()
    };
    assert!(!export(&path, "261").status.success());
    assert!(!path.exists());
    assert_eq!(snapshot(export(&path, "258")), base);
    let receipt = fs::read_to_string(&path).unwrap();
    assert!(receipt.contains("\"schema_version\":\"tit/recovery-report/v1\""));
    assert!(receipt.contains("\"daily_closes\":\"2\""));
    assert!(receipt.contains("\"enqueue_live_alerts\":false"));
    assert!(!export(&path, "0").status.success());
    assert_eq!(fs::read_to_string(&path).unwrap(), receipt);
    assert!(!export(&store, "0").status.success());
    assert_eq!(
        snapshot(Daemon::spawn(&mut daemon(&store)).complete()),
        base
    );
}

#[test]
fn cli_activation_and_rollback_are_compare_and_swap_across_reopens() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let run = |args: &[&str]| Daemon::spawn(daemon(&store).args(args)).complete();
    let base = snapshot(run(&[]));
    verify_demo(&base);

    let activated = snapshot(run(&["--periods", "21,50,233", "--expected", "1"]));
    assert_eq!(activated.config_revision, 2);
    assert_eq!(activated.seq, base.seq + 1);
    assert_eq!(activated.available_at, base.available_at);
    let bars = fixture::daily(1, START_BARS);
    verify_calculation(&activated, &bars, &[21, 50, 233]);

    failure(
        run(&["--periods", "9,21", "--expected", "1"]),
        "stale activation",
    );
    failure(run(&["--rollback", "--expected", "1"]), "stale activation");
    assert_eq!(
        snapshot(run(&[])),
        activated,
        "rejected update mutated state"
    );

    let rollback = snapshot(run(&["--rollback", "--expected", "2"]));
    let mut expected = base;
    expected.seq = activated.seq + 1;
    expected.config_revision = 3;
    assert_eq!(rollback, expected);
    assert_eq!(snapshot(run(&[])), rollback, "rollback was not durable");
}

#[test]
fn cli_rejects_invalid_csv_and_imports_historical_rows_idempotently() {
    const SERIES: &str = "moex.tqbr.sber.trades.raw.d1";
    const HEADER: &str = "date,open,high,low,close,volume,revision,available_at\n";
    const FIRST_AVAILABILITY: i64 = 1_704_153_600;

    let scratch = Scratch::new();
    let store = scratch.store();
    let csv = scratch.0.join("history.csv");
    let history = || {
        let mut command = daemon(&store);
        command.args(["--series", SERIES]);
        command
    };
    let import = || Daemon::spawn(history().arg("--import").arg(&csv)).complete();
    let bars = fixture::daily(2, 2);
    let mut valid = HEADER.to_owned();
    for (index, TimedBar { bar, .. }) in bars.iter().enumerate() {
        use std::fmt::Write as _;
        writeln!(
            valid,
            "{},{},{},{},{},{},1,{}",
            bar.date,
            bar.open,
            bar.high,
            bar.low,
            bar.close,
            bar.volume,
            FIRST_AVAILABILITY + index as i64 * 86_400
        )
        .unwrap();
    }
    let first = valid.lines().nth(1).unwrap();
    fs::write(
        &csv,
        format!("{HEADER}{first}\n2024-01-02,broken,1,1,1,1,1,0\n"),
    )
    .unwrap();
    failure(import(), "line 3: invalid integer");
    failure(Daemon::spawn(&mut history()).complete(), "no history");

    fs::write(&csv, valid).unwrap();
    let imported = snapshot(import());
    assert_eq!(imported.seq, 2);
    assert_eq!(imported.quality, Quality::Historical);
    assert_eq!(imported.binding.namespace, "history");
    assert_eq!(imported.binding.series, SERIES);
    assert_eq!(imported.available_at, FIRST_AVAILABILITY + 86_400);
    verify_calculation(&imported, &bars, DEFAULT_PERIODS);
    assert_eq!(
        snapshot(import()),
        imported,
        "duplicate CSV changed a commit"
    );
}
