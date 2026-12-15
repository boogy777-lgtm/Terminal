use std::collections::VecDeque;
use std::fs;
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::num::{NonZeroU32, NonZeroU64};
use std::process::Command;

use sha2::{Digest, Sha256};
use terminal_update::weights::{
    transfer, Error, Limits, Partial, Request, Response, ResponseKind, Staging, Transport,
};
use terminal_update::Cancellation;
use terminal_update_github::weights::{object, PrivateStage};

fn id(n: u64) -> NonZeroU64 {
    NonZeroU64::new(n).unwrap()
}

#[test]
fn subprocess_lock_probe() {
    if let Some(root) = std::env::var_os("TERMINAL_WEIGHTS_LOCK_TEST") {
        assert!(PrivateStage::open(std::path::Path::new(&root)).is_err());
    }
}

#[test]
fn lock_rejects_another_process() {
    let root = tempfile::tempdir().unwrap();
    let _stage = PrivateStage::open(root.path()).unwrap();
    let result = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "subprocess_lock_probe"])
        .env("TERMINAL_WEIGHTS_LOCK_TEST", root.path())
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "subprocess rejected lock incorrectly"
    );
}
fn file(n: u64) -> terminal_update::weights::Object {
    object(id(n), 6, Sha256::digest(b"abcdef").into())
}
fn limits(attempts: u32) -> Limits {
    Limits {
        attempts: NonZeroU32::new(attempts).unwrap(),
        max_file_bytes: 6,
        max_transfer_bytes: 100,
    }
}
#[derive(Default)]
struct Fixtures {
    responses: VecDeque<(ResponseKind, Vec<u8>)>,
    ranges: Vec<Option<(u64, String)>>,
}
impl Transport for Fixtures {
    type Body = Cursor<Vec<u8>>;
    fn open(&mut self, req: Request<'_>, _: &dyn Cancellation) -> io::Result<Response<Self::Body>> {
        self.ranges
            .push(req.range.map(|range| (range.offset, range.if_range.into())));
        let (kind, body) = self
            .responses
            .pop_front()
            .ok_or_else(|| io::Error::other("no fixture"))?;
        Ok(Response {
            kind,
            body: Cursor::new(body),
        })
    }
}
fn full(tag: &str, body: &[u8]) -> (ResponseKind, Vec<u8>) {
    (
        ResponseKind::Full {
            etag: Some(tag.into()),
        },
        body.into(),
    )
}
fn partial(tag: &str, body: &[u8]) -> (ResponseKind, Vec<u8>) {
    (
        ResponseKind::Partial {
            etag: Some(tag.into()),
            start: 3,
            end: 5,
            total: 6,
        },
        body.into(),
    )
}

#[test]
fn file_reopens_across_transfer_calls_and_holds_exclusive_lock() {
    let root = tempfile::tempdir().unwrap();
    let mut stage = PrivateStage::open(root.path()).unwrap();
    assert!(PrivateStage::open(root.path()).is_err());
    let mut first = Fixtures::default();
    first.responses.push_back(full("\"v1\"", b"abc"));
    assert!(matches!(
        transfer(&file(42), &mut stage, &mut first, limits(1), &()),
        Err(Error::Attempts)
    ));
    drop(stage);
    let mut stage = PrivateStage::open(root.path()).unwrap();
    let mut second = Fixtures::default();
    second.responses.push_back(partial("\"v1\"", b"def"));
    let mut verified = transfer(&file(42), &mut stage, &mut second, limits(1), &()).unwrap();
    let mut output = Vec::new();
    verified.read_to_end(&mut output).unwrap();
    assert_eq!(output, b"abcdef");
    assert_eq!(second.ranges, [Some((3, "\"v1\"".into()))]);
    assert!(PrivateStage::open(root.path()).is_err());
}

#[test]
fn changed_object_reset_and_range_200_do_not_mix_old_and_new_bytes() {
    let root = tempfile::tempdir().unwrap();
    let mut stage = PrivateStage::open(root.path()).unwrap();
    stage
        .reset(&Partial {
            object: file(41),
            etag: Some("\"v1\"".into()),
        })
        .unwrap();
    stage.write_all(b"old").unwrap();
    drop(stage);
    let mut stage = PrivateStage::open(root.path()).unwrap();
    let mut fixtures = Fixtures::default();
    fixtures.responses.push_back(full("\"v2\"", b"abcdef"));
    let mut verified = transfer(&file(42), &mut stage, &mut fixtures, limits(1), &()).unwrap();
    let mut result = Vec::new();
    verified.read_to_end(&mut result).unwrap();
    assert_eq!(result, b"abcdef");
    assert_eq!(fixtures.ranges, [None]);
    stage
        .reset(&Partial {
            object: file(42),
            etag: Some("\"v1\"".into()),
        })
        .unwrap();
    stage.write_all(b"old").unwrap();
    let mut fixtures = Fixtures::default();
    fixtures.responses.push_back(full("\"v2\"", b"abcdef"));
    let mut verified = transfer(&file(42), &mut stage, &mut fixtures, limits(1), &()).unwrap();
    result.clear();
    verified.read_to_end(&mut result).unwrap();
    assert_eq!(result, b"abcdef");
    assert_eq!(fixtures.ranges, [Some((3, "\"v1\"".into()))]);
}

#[test]
fn invalid_or_oversized_metadata_fails_closed_and_resets() {
    let root = tempfile::tempdir().unwrap();
    let mut stage = PrivateStage::open(root.path()).unwrap();
    stage
        .reset(&Partial {
            object: file(42),
            etag: Some("\"v1\"".into()),
        })
        .unwrap();
    stage.write_all(b"old").unwrap();
    drop(stage);
    fs::write(root.path().join(".weights.meta"), vec![b'x'; 4097]).unwrap();
    let mut stage = PrivateStage::open(root.path()).unwrap();
    assert!(stage.metadata().unwrap().is_none());
    let mut fixtures = Fixtures::default();
    fixtures.responses.push_back(full("\"v2\"", b"abcdef"));
    let mut verified = transfer(&file(42), &mut stage, &mut fixtures, limits(1), &()).unwrap();
    let mut output = Vec::new();
    verified.read_to_end(&mut output).unwrap();
    assert_eq!(output, b"abcdef");
    assert_eq!(fixtures.ranges, [None]);
}

#[test]
fn mismatch_etag_then_restart_and_invalid_id_rejected() {
    let root = tempfile::tempdir().unwrap();
    let mut stage = PrivateStage::open(root.path()).unwrap();
    let mut bad = file(42);
    bad.identity = "042".into();
    assert!(stage
        .reset(&Partial {
            object: bad,
            etag: None
        })
        .is_err());
    stage
        .reset(&Partial {
            object: file(42),
            etag: Some("\"v1\"".into()),
        })
        .unwrap();
    stage.write_all(b"abc").unwrap();
    let mut fixtures = Fixtures::default();
    fixtures.responses.push_back(partial("\"changed\"", b"def"));
    fixtures.responses.push_back(full("\"v2\"", b"abcdef"));
    let mut verified = transfer(&file(42), &mut stage, &mut fixtures, limits(2), &()).unwrap();
    let mut output = Vec::new();
    verified.read_to_end(&mut output).unwrap();
    assert_eq!(output, b"abcdef");
    assert_eq!(fixtures.ranges, [Some((3, "\"v1\"".into())), None]);
    assert_eq!(stage.seek(SeekFrom::End(0)).unwrap(), 6);
}
