use std::io::{self, BufRead, BufReader, Cursor, Read, Write};
use std::num::{NonZeroU32, NonZeroU64};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use sha2::{Digest, Sha256};
use terminal_update::weights::{Limits, Object, Request, Response, ResponseKind, Transport};
use terminal_update::Cancellation;
use terminal_update_github::weights::object;
use terminal_update_github::weights::package::{Error, Store};

const OLD: &[u8] = b"GGUF fixture old";
const NEW: &[u8] = b"GGUF fixture new";

fn trusted(id: u64, bytes: &[u8]) -> Object {
    object(
        NonZeroU64::new(id).unwrap(),
        bytes.len() as u64,
        Sha256::digest(bytes).into(),
    )
}
fn limits() -> Limits {
    Limits {
        attempts: NonZeroU32::new(1).unwrap(),
        max_file_bytes: 4096,
        max_transfer_bytes: 4096,
    }
}
struct Fixture {
    bytes: Vec<u8>,
    calls: usize,
}
impl Fixture {
    fn new(bytes: &[u8]) -> Self {
        Self {
            bytes: bytes.into(),
            calls: 0,
        }
    }
}
impl Transport for Fixture {
    type Body = Cursor<Vec<u8>>;
    fn open(&mut self, _: Request<'_>, _: &dyn Cancellation) -> io::Result<Response<Self::Body>> {
        self.calls += 1;
        Ok(Response {
            kind: ResponseKind::Full {
                etag: Some("\"fixture\"".into()),
            },
            body: Cursor::new(self.bytes.clone()),
        })
    }
}
fn install(store: &mut Store, obj: &Object, bytes: &[u8]) {
    store
        .install(obj, &mut Fixture::new(bytes), limits(), 4096, &())
        .unwrap();
}
fn read_installed(store: &mut Store, obj: &Object) -> Vec<u8> {
    let mut installed = store.open_verified(obj, &()).unwrap();
    let mut bytes = vec![];
    installed.read_to_end(&mut bytes).unwrap();
    bytes
}

#[test]
fn installation_reopen_verified_read_and_lifetime_lock() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(root.path()).unwrap();
    let old = trusted(1, OLD);
    install(&mut store, &old, OLD);
    drop(store);
    let mut store = Store::open(root.path()).unwrap();
    let mut handle = store.open_verified(&old, &()).unwrap();
    assert!(handle.path().ends_with(".weights.a.gguf"));
    let mut bytes = Vec::new();
    handle.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, OLD);
    assert!(Store::open(root.path()).is_err());
}

#[test]
fn cancellation_quota_wrong_hash_and_identity_keep_old() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(root.path()).unwrap();
    let old = trusted(1, OLD);
    let new = trusted(2, NEW);
    install(&mut store, &old, OLD);
    let mut fixture = Fixture::new(NEW);
    assert!(matches!(
        store.install(&new, &mut fixture, limits(), 0, &()),
        Err(Error::Quota)
    ));
    assert_eq!(fixture.calls, 0);
    assert!(matches!(
        store.install(&new, &mut fixture, limits(), 4096, &AtomicBool::new(true)),
        Err(Error::Cancelled)
    ));
    assert!(store
        .install(&new, &mut Fixture::new(OLD), limits(), 4096, &())
        .is_err());
    assert_eq!(read_installed(&mut store, &old), OLD);
    assert!(matches!(
        store.open_verified(&new, &()),
        Err(Error::Mismatch)
    ));
    let same_bytes_other_identity = trusted(999, OLD);
    assert!(matches!(
        store.open_verified(&same_bytes_other_identity, &()),
        Err(Error::Mismatch)
    ));
    install(&mut store, &new, NEW);
    assert_eq!(read_installed(&mut store, &new), NEW);
    assert!(matches!(
        store.open_verified(&old, &()),
        Err(Error::Mismatch)
    ));
}

struct CancelBody(Arc<AtomicBool>);
impl Read for CancelBody {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        buf[0] = b'G';
        self.0.store(true, Ordering::Release);
        Ok(1)
    }
}
struct CancelTransport(Arc<AtomicBool>);
impl Transport for CancelTransport {
    type Body = CancelBody;
    fn open(&mut self, _: Request<'_>, _: &dyn Cancellation) -> io::Result<Response<Self::Body>> {
        Ok(Response {
            kind: ResponseKind::Full {
                etag: Some("\"fixture\"".into()),
            },
            body: CancelBody(self.0.clone()),
        })
    }
}

#[test]
fn mid_download_cancellation_preserves_the_installed_model() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(root.path()).unwrap();
    let old = trusted(1, OLD);
    install(&mut store, &old, OLD);
    let flag = Arc::new(AtomicBool::new(false));
    assert!(matches!(
        store.install(
            &trusted(2, NEW),
            &mut CancelTransport(flag.clone()),
            limits(),
            4096,
            &*flag,
        ),
        Err(Error::Transfer(terminal_update::weights::Error::Cancelled))
    ));
    assert_eq!(read_installed(&mut store, &old), OLD);
}

#[test]
fn corrupt_bytes_and_pointer_are_rejected_after_reopen() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(root.path()).unwrap();
    let old = trusted(1, OLD);
    install(&mut store, &old, OLD);
    let path = store.open_verified(&old, &()).unwrap().path().to_owned();
    drop(store);
    std::fs::write(&path, b"GGUF fixture BAD").unwrap();
    let mut store = Store::open(root.path()).unwrap();
    assert!(matches!(
        store.open_verified(&old, &()),
        Err(Error::Mismatch)
    ));
    let pointer = root.path().join(".weights.current");
    let saved = std::fs::read(&pointer).unwrap();
    std::fs::write(&pointer, b"partial pointer").unwrap();
    assert!(matches!(
        store.install(
            &trusted(2, NEW),
            &mut Fixture::new(NEW),
            limits(),
            4096,
            &()
        ),
        Err(Error::Conflict)
    ));
    assert_eq!(std::fs::read(&path).unwrap(), b"GGUF fixture BAD");
    std::fs::write(&pointer, saved).unwrap();
}

struct BlockingBody {
    first: bool,
}
impl Read for BlockingBody {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.first {
            self.first = false;
            buf[..3].copy_from_slice(&NEW[..3]);
            Ok(3)
        } else {
            println!("PARTIAL_DOWNLOAD_READY");
            io::stdout().flush()?;
            let mut input = [0];
            io::stdin().read_exact(&mut input)?;
            Ok(0)
        }
    }
}
struct BlockingTransport;
impl Transport for BlockingTransport {
    type Body = BlockingBody;
    fn open(&mut self, _: Request<'_>, _: &dyn Cancellation) -> io::Result<Response<Self::Body>> {
        Ok(Response {
            kind: ResponseKind::Full {
                etag: Some("\"new\"".into()),
            },
            body: BlockingBody { first: true },
        })
    }
}

#[test]
fn abrupt_replacement_child() {
    let Some(root) = std::env::var_os("TERMINAL_INSTALL_CRASH_TEST") else {
        return;
    };
    let mut store = Store::open(std::path::Path::new(&root)).unwrap();
    let _ = store.install(
        &trusted(2, NEW),
        &mut BlockingTransport,
        limits(),
        4096,
        &(),
    );
    panic!("child must be terminated during the blocked transfer");
}

#[test]
fn killed_replacement_download_preserves_old_after_process_restart() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(root.path()).unwrap();
    let old = trusted(1, OLD);
    install(&mut store, &old, OLD);
    drop(store);
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "abrupt_replacement_child", "--nocapture"])
        .env("TERMINAL_INSTALL_CRASH_TEST", root.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    loop {
        line.clear();
        assert_ne!(
            stdout.read_line(&mut line).unwrap(),
            0,
            "child exited early"
        );
        if line.contains("PARTIAL_DOWNLOAD_READY") {
            break;
        }
    }
    child.kill().unwrap();
    child.wait().unwrap();
    let mut store = Store::open(root.path()).unwrap();
    assert_eq!(read_installed(&mut store, &old), OLD);
    assert!(matches!(
        store.open_verified(&trusted(2, NEW), &()),
        Err(Error::Mismatch)
    ));
}
