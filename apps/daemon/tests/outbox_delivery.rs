//! AT-16 (round 8), Windows x64, Rust 1.100.1, bundled libsqlite3-sys 0.35.0.
//! `cargo test --offline --locked -p terminal-daemon -j 2 --test outbox_delivery`

use std::{
    env, fs,
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use terminal_application::journal::{
    ApplyOutcome, Checkpoint, EventMetadata, Finality, Journal, JournalEntry, OutboxMessage,
    ProjectionKey, Record, RecoveryJournal,
};
use terminal_storage::SqliteJournal;

const PHASE: &str = "TERMINAL_OUTBOX_DELIVERY_TEST_PHASE";
const READY: &str = "outbox-crash-boundary-ready";
const ACK: &str = "outbox-acked: ";
const SOURCE_DB: &str = "source.sqlite";
const RECEIVER_DB: &str = "receiver.sqlite";
const INPUT: &str = "daily-candles";
const LEDGER: &str = "applied-credits";
const LIVE: &str = "LIVE";
const REPLAY: &str = "REPLAY";

struct TestDir(PathBuf);
impl TestDir {
    fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = env::temp_dir().join(format!("terminal-outbox-{}-{nonce}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn input() -> JournalEntry {
    JournalEntry {
        record: Record {
            sequence: 1,
            timestamp: 100,
            revision: 1,
            payload: vec![42],
        },
        metadata: Some(EventMetadata {
            event_id: "bar/1".into(),
            event_type: "CandleClosed".into(),
            schema_version: 1,
            normalization_version: 1,
            received_at: 101,
            available_at: Some(101),
            source_sequence: Some(1),
            causation_id: None,
            correlation_id: None,
            quality: "Demo".into(),
            finality: Finality::Final,
        }),
    }
}

fn credit(sequence: u64, amount: u8) -> OutboxMessage {
    OutboxMessage {
        id: format!("credit/{sequence}"),
        payload: vec![amount],
    }
}

fn projections() -> [(ProjectionKey, Checkpoint, OutboxMessage); 4] {
    [
        (LIVE, "graph-a", 1, credit(1, 7)),
        (LIVE, "graph-b", 1, credit(2, 11)),
        (LIVE, "graph-a", 2, credit(1, 7)),
        (REPLAY, "graph-a", 1, credit(1, 7)),
    ]
    .map(|(namespace, consumer, generation, effect)| {
        let key = ProjectionKey {
            namespace: namespace.into(),
            consumer_id: consumer.into(),
            config_generation: generation,
            stream: INPUT.into(),
        };
        let state = format!("{namespace}/{consumer}/{generation}").into_bytes();
        (
            key,
            Checkpoint {
                applied_cursor: 1,
                state,
            },
            effect,
        )
    })
}

// The receiver's effect is a durable ledger credit, not an in-memory receipt.
// In this receiver protocol the stable credit ID names its immutable ledger slot.
fn apply_credit(receiver: &SqliteJournal, message: &OutboxMessage) {
    let sequence = message.id.strip_prefix("credit/").unwrap().parse().unwrap();
    assert!(matches!(message.payload.as_slice(), [1..=255]));
    receiver
        .append(
            LEDGER,
            &[Record {
                sequence,
                timestamp: 100,
                revision: 1,
                payload: message.payload.clone(),
            }],
        )
        .unwrap();
}

fn wait_to_be_killed() -> ! {
    {
        let mut stdout = io::stdout().lock();
        writeln!(stdout, "\n{READY}").unwrap();
        stdout.flush().unwrap();
    }
    let _ = io::stdin().read(&mut [0]).unwrap();
    panic!("worker must be killed while its stdin is still open");
}

#[test]
#[ignore = "spawned explicitly by the process-level outbox test"]
fn outbox_delivery_worker() {
    let Ok(phase) = env::var(PHASE) else {
        return;
    };
    let source = SqliteJournal::open(SOURCE_DB).unwrap();
    if phase == "before-publish" {
        source.append_events(INPUT, &[input()]).unwrap();
        for (key, checkpoint, effect) in projections() {
            assert_eq!(source.checkpoint(&key, None).unwrap(), None, "{key:?}");
            assert_eq!(
                source.commit(&key, 0, &checkpoint, &[effect]).unwrap(),
                ApplyOutcome::Committed
            );
        }
        wait_to_be_killed();
    }
    assert!(matches!(phase.as_str(), "before-ack" | "deliver"));
    let receiver = SqliteJournal::open(RECEIVER_DB).unwrap();
    for message in source.pending_outbox(LIVE, 8).unwrap() {
        apply_credit(&receiver, &message);
        if phase == "before-ack" {
            wait_to_be_killed();
        }
        source.acknowledge_outbox(LIVE, &message.id).unwrap();
        println!("\n{ACK}{}", message.id);
    }
}

fn worker(dir: &Path, phase: &str) -> Command {
    let mut command = Command::new(env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "outbox_delivery_worker",
            "--ignored",
            "--nocapture",
        ])
        .env(PHASE, phase)
        .current_dir(dir);
    command
}

fn crash_at(dir: &Path, phase: &str) {
    let mut child = worker(dir, phase)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let output = child.stdout.take().unwrap();
    let (send, receive) = mpsc::channel();
    let reader = thread::spawn(move || {
        let ready = BufReader::new(output)
            .lines()
            .map_while(Result::ok)
            .any(|line| line == READY);
        let _ = send.send(ready);
    });
    let ready = receive.recv_timeout(Duration::from_secs(30));
    let killed = child.kill();
    let status = child.wait().unwrap();
    reader.join().unwrap();
    assert_eq!(
        ready,
        Ok(true),
        "{phase}: worker did not reach the crash boundary"
    );
    killed.unwrap();
    assert!(!status.success(), "{phase}: worker exited normally");
}

#[test]
fn durable_outbox_recovers_after_commit_and_lost_ack_without_duplicate_credit() {
    let dir = TestDir::new();
    let source_path = dir.0.join(SOURCE_DB);
    let receiver_path = dir.0.join(RECEIVER_DB);
    let pending = [credit(1, 7), credit(2, 11)];
    crash_at(&dir.0, "before-publish");
    assert!(
        !receiver_path.exists(),
        "publication before the commit crash"
    );
    {
        let source = SqliteJournal::open(&source_path).unwrap();
        source.append_events(INPUT, &[input()]).unwrap();
        let mut entries = Vec::new();
        source.read_events_into(INPUT, 0, 8, &mut entries).unwrap();
        assert_eq!(entries, [input()]);
        for (key, checkpoint, _) in projections() {
            let retry = Checkpoint {
                state: vec![99],
                ..checkpoint.clone()
            };
            assert_eq!(
                source.commit(&key, 0, &retry, &[credit(3, 99)]).unwrap(),
                ApplyOutcome::AlreadyApplied
            );
            assert_eq!(
                source.checkpoint(&key, None).unwrap(),
                Some(checkpoint),
                "{key:?}"
            );
        }
        assert_eq!(source.pending_outbox(LIVE, 8).unwrap(), pending);
    }

    crash_at(&dir.0, "before-ack");
    {
        let receiver = SqliteJournal::open(&receiver_path).unwrap();
        let effects = receiver.read(LEDGER, 0, 8).unwrap();
        assert_eq!(effects.len(), 1);
        assert_eq!(
            (effects[0].sequence, effects[0].payload.as_slice()),
            (1, &[7][..])
        );
        let source = SqliteJournal::open(&source_path).unwrap();
        assert_eq!(
            source.pending_outbox(LIVE, 8).unwrap(),
            pending,
            "the crash lost the acknowledgement, not the credit"
        );
    }

    let delivery = worker(&dir.0, "deliver").output().unwrap();
    let stdout = String::from_utf8(delivery.stdout).unwrap();
    assert!(
        delivery.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&delivery.stderr)
    );
    let acked: Vec<_> = stdout
        .lines()
        .filter_map(|line| line.strip_prefix(ACK))
        .collect();
    assert_eq!(
        acked,
        ["credit/1", "credit/2"],
        "expected a retry and one new delivery"
    );
    let receiver = SqliteJournal::open(&receiver_path).unwrap();
    let effects: Vec<_> = receiver
        .read(LEDGER, 0, 8)
        .unwrap()
        .into_iter()
        .map(|record| (record.sequence, record.payload[0]))
        .collect();
    assert_eq!(
        effects,
        [(1, 7), (2, 11)],
        "each durable credit must be applied once"
    );
    let source = SqliteJournal::open(&source_path).unwrap();
    assert!(source.pending_outbox(LIVE, 8).unwrap().is_empty());
    assert_eq!(source.pending_outbox(REPLAY, 8).unwrap(), [credit(1, 7)]);
    for (key, checkpoint, _) in projections() {
        assert_eq!(
            source.checkpoint(&key, None).unwrap(),
            Some(checkpoint),
            "{key:?}"
        );
    }
}
