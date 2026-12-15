use std::cell::Cell;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use terminal_application::archive::*;
use terminal_application::Ema;
use terminal_archive_yandex::{seal, ArchiveWorker, LocalHistory, Published, SealedSegment};

fn component(value: &str) -> Component {
    Component::new(value).unwrap()
}

fn identity() -> ArchiveId {
    ArchiveId {
        account: component("verified-account"),
        dataset: component("dataset-v1"),
    }
}

fn series() -> SeriesIdentity {
    SeriesIdentity {
        id: component("series"),
        venue: component("MOEX"),
        board: component("TQBR"),
        product: component("stock"),
        provider: component("provider"),
        route_epoch: 2,
        channel: component("close"),
        resolution: component("1m"),
        price_basis: component("trade"),
        adjustment: component("none"),
        units: component("RUB"),
        scale: 2,
        calendar_revision: component("cal-v1"),
        normalizer_revision: component("norm-v1"),
    }
}

fn metadata(from_ms: i64, to_ms: i64) -> SegmentMeta {
    SegmentMeta {
        series: series(),
        range: Window { from_ms, to_ms },
        records: 2,
        finalised: true,
        gaps: vec![],
        revision: 0,
        supersedes: None,
    }
}

struct Policy(ExportPermission);

impl ExportPolicy for Policy {
    fn cloud_export(&self, _: &SeriesIdentity) -> ExportPermission {
        self.0
    }
}

const GRANT: Policy = Policy(ExportPermission::Granted);

struct Source {
    rows: std::vec::IntoIter<HistoryRow>,
    reads: usize,
}

impl Source {
    fn two(start: i64, price: i64) -> Self {
        Self {
            rows: vec![
                HistoryRow {
                    event_ms: start,
                    received_ms: start + 1,
                    available_ms: None,
                    scaled_value: price,
                },
                HistoryRow {
                    event_ms: start + 1,
                    received_ms: start + 1,
                    available_ms: Some(start + 1),
                    scaled_value: price + 1,
                },
            ]
            .into_iter(),
            reads: 0,
        }
    }
}

impl HistorySnapshot for Source {
    fn next_row(&mut self) -> Result<Option<HistoryRow>> {
        self.reads += 1;
        Ok(self.rows.next())
    }
}

#[derive(Default)]
struct Sink(Vec<(ObjectRef, SegmentMeta, Vec<HistoryRow>)>);

impl HistoryImport for Sink {
    fn import_verified(
        &mut self,
        object: ObjectRef,
        meta: &SegmentMeta,
        requested: Window,
        rows: &[HistoryRow],
    ) -> Result<()> {
        assert!(rows.iter().all(|row| requested.contains(row.event_ms)));
        if !self.0.iter().any(|(seen, _, _)| *seen == object) {
            self.0.push((object, meta.clone(), rows.to_vec()));
        }
        Ok(())
    }
}

type GetHook = Box<dyn FnOnce(&mut Remote)>;

struct Remote {
    id: ArchiveId,
    requests: usize,
    puts: Vec<ObjectKey>,
    objects: HashMap<ObjectKey, Vec<u8>>,
    invisible: HashMap<ObjectKey, Vec<u8>>,
    delayed_upload: bool,
    delayed_manifest: bool,
    lose_manifest_reply: bool,
    conflicting_upload: Option<Vec<u8>>,
    statuses: Vec<Error>,
    gets: Vec<ObjectKey>,
    after_get: Option<(ObjectKey, GetHook)>,
    fail_after_partial_segment: bool,
    segment_starts: Vec<Vec<u8>>,
    max_read_buffer: usize,
    fail_after_partial_get: bool,
    segment_get_starts: Vec<Vec<u8>>,
    max_write_buffer: usize,
}

impl Remote {
    fn new() -> Self {
        Self {
            id: identity(),
            requests: 0,
            puts: vec![],
            objects: HashMap::new(),
            invisible: HashMap::new(),
            delayed_upload: false,
            delayed_manifest: false,
            lose_manifest_reply: false,
            conflicting_upload: None,
            statuses: vec![],
            gets: vec![],
            after_get: None,
            fail_after_partial_segment: false,
            segment_starts: vec![],
            max_read_buffer: 0,
            fail_after_partial_get: false,
            segment_get_starts: vec![],
            max_write_buffer: 0,
        }
    }
}

impl ArchiveStore for Remote {
    fn identity(&self) -> &ArchiveId {
        &self.id
    }

    fn put(
        &mut self,
        key: ObjectKey,
        size: u64,
        input: &mut dyn Read,
        budget: Budget<'_>,
    ) -> Result<Put> {
        self.requests += 1;
        budget.check()?;
        self.puts.push(key);
        if let Some(error) = self.statuses.pop() {
            return Err(error);
        }
        if self.objects.contains_key(&key) {
            return Ok(Put::AlreadyExists);
        }
        let mut bytes = vec![];
        if matches!(key, ObjectKey::Segment(_)) {
            let mut chunk = [0; BUFFER_BYTES];
            loop {
                let cap = if self.fail_after_partial_segment {
                    1024
                } else {
                    chunk.len()
                };
                self.max_read_buffer = self.max_read_buffer.max(cap);
                let count = input.read(&mut chunk[..cap]).unwrap();
                if count == 0 {
                    break;
                }
                if bytes.is_empty() {
                    self.segment_starts.push(chunk[..count.min(16)].to_vec());
                }
                if self.fail_after_partial_segment {
                    self.fail_after_partial_segment = false;
                    return Err(Error::HrefExpired);
                }
                bytes.extend_from_slice(&chunk[..count]);
            }
        } else {
            input.read_to_end(&mut bytes).unwrap();
        }
        assert_eq!(bytes.len() as u64, size);
        if let Some(conflicting) = self.conflicting_upload.take() {
            self.objects.insert(key, conflicting);
            return Ok(Put::AlreadyExists);
        }
        if self.delayed_upload
            || (self.delayed_manifest && matches!(key, ObjectKey::Manifest { .. }))
        {
            self.delayed_upload = false;
            self.delayed_manifest = false;
            self.invisible.insert(key, bytes);
            return Ok(Put::Pending);
        }
        self.objects.insert(key, bytes);
        if self.lose_manifest_reply && matches!(key, ObjectKey::Manifest { .. }) {
            self.lose_manifest_reply = false;
            return Err(Error::Transient);
        }
        Ok(Put::Created)
    }

    fn get(
        &mut self,
        key: ObjectKey,
        limit: u64,
        output: &mut dyn Write,
        budget: Budget<'_>,
    ) -> Result<u64> {
        self.requests += 1;
        budget.check()?;
        self.gets.push(key);
        let bytes = self.objects.get(&key).ok_or(Error::Missing)?;
        if bytes.len() as u64 > limit {
            return Err(Error::Limit);
        }
        if matches!(key, ObjectKey::Segment(_)) {
            self.segment_get_starts
                .push(bytes[..bytes.len().min(16)].to_vec());
            if self.fail_after_partial_get {
                self.fail_after_partial_get = false;
                let part = &bytes[..bytes.len().min(1024)];
                self.max_write_buffer = self.max_write_buffer.max(part.len());
                output.write_all(part).map_err(|_| Error::LocalIo)?;
                return Err(Error::Transient);
            }
            for chunk in bytes.chunks(BUFFER_BYTES) {
                self.max_write_buffer = self.max_write_buffer.max(chunk.len());
                output.write_all(chunk).map_err(|_| Error::LocalIo)?;
            }
        } else {
            output.write_all(bytes).map_err(|_| Error::LocalIo)?;
        }
        let len = bytes.len() as u64;
        if self
            .after_get
            .as_ref()
            .is_some_and(|(target, _)| *target == key)
        {
            let (_, hook) = self.after_get.take().unwrap();
            hook(self);
        }
        Ok(len)
    }

    fn size(&mut self, key: ObjectKey, budget: Budget<'_>) -> Result<u64> {
        self.requests += 1;
        budget.check()?;
        self.objects
            .get(&key)
            .map(|bytes| bytes.len() as u64)
            .ok_or(Error::Missing)
    }

    fn manifests(&mut self, offset: u32, limit: u32, budget: Budget<'_>) -> Result<Vec<ObjectKey>> {
        self.requests += 1;
        budget.check()?;
        let mut manifests: Vec<_> = self
            .objects
            .keys()
            .filter_map(|key| match *key {
                ObjectKey::Manifest { generation, hash } => Some((generation, hash, *key)),
                _ => None,
            })
            .collect();
        manifests
            .sort_unstable_by_key(|&(generation, hash, _)| std::cmp::Reverse((generation, hash)));
        Ok(manifests
            .into_iter()
            .skip(offset as usize)
            .take(limit as usize)
            .map(|(_, _, key)| key)
            .collect())
    }
}

fn worker(directory: &TempDir) -> ArchiveWorker {
    ArchiveWorker::open(
        &directory.path().join("jobs.sqlite"),
        directory.path(),
        identity(),
    )
    .unwrap()
}

fn budget(cancelled: &AtomicBool) -> Budget<'_> {
    Budget {
        deadline: Instant::now() + Duration::from_secs(20),
        cancelled,
    }
}

fn sealed(
    directory: &TempDir,
    meta: &SegmentMeta,
    value: i64,
    budget: Budget<'_>,
) -> SealedSegment {
    seal(
        directory.path(),
        &GRANT,
        meta,
        &mut Source::two(meta.range.from_ms, value),
        budget,
    )
    .unwrap()
}

fn append(
    directory: &TempDir,
    worker: &mut ArchiveWorker,
    remote: &mut Remote,
    meta: &SegmentMeta,
    value: i64,
    budget: Budget<'_>,
) -> (ObjectRef, Published) {
    let segment = sealed(directory, meta, value, budget);
    let object = segment.object();
    let job = worker
        .prepare(remote, &GRANT, vec![segment], budget)
        .unwrap();
    assert_eq!(worker.publish(remote, &GRANT, budget).unwrap(), Some(job));
    (object, job)
}

#[test]
fn seal_rechecks_export_before_reading_the_snapshot() {
    let directory = tempfile::tempdir().unwrap();
    let cancelled = AtomicBool::new(false);
    let budget = budget(&cancelled);
    let mut source = Source::two(0, 100);
    let meta = metadata(0, 10);
    for permission in [ExportPermission::Denied, ExportPermission::Unknown] {
        assert!(matches!(
            seal(
                directory.path(),
                &Policy(permission),
                &meta,
                &mut source,
                budget
            ),
            Err(Error::ExportDenied)
        ));
        assert_eq!(source.reads, 0);
    }
    assert_eq!(directory.path().read_dir().unwrap().count(), 0);
}

#[test]
fn export_preflight_preserves_local_analytics_and_revocation_pauses_a_job() {
    let directory = tempfile::tempdir().unwrap();
    let cancelled = AtomicBool::new(false);
    let budget = budget(&cancelled);
    let meta = metadata(0, 10);
    let seal_calls = Cell::new(0);
    // At the caller boundary, use the production policy port before even calling the codec.
    let prepare =
        |policy: &Policy, source: &mut Source, worker: &mut ArchiveWorker, remote: &mut Remote| {
            require_export(policy, &meta.series)?;
            seal_calls.set(seal_calls.get() + 1);
            let segment = seal(directory.path(), policy, &meta, source, budget)?;
            worker.prepare(remote, policy, vec![segment], budget)
        };
    let mut remote = Remote::new();
    let mut worker = worker(&directory);

    for permission in [ExportPermission::Denied, ExportPermission::Unknown] {
        let mut source = Source::two(0, 100);
        let mut ema = Ema::new(2);
        assert_eq!(ema.update(source.rows.as_slice()[0].scaled_value), None);
        assert_eq!(
            prepare(&Policy(permission), &mut source, &mut worker, &mut remote),
            Err(Error::ExportDenied)
        );
        assert_eq!(seal_calls.get(), 0);
        assert_eq!(source.reads, 0);
        assert_eq!(remote.requests, 0);
        assert_eq!(worker.status().unwrap().pending_job, None);
        assert_eq!(
            ema.update(source.rows.as_slice()[1].scaled_value),
            Some(100.5)
        );
    }

    let job = prepare(&GRANT, &mut Source::two(0, 100), &mut worker, &mut remote).unwrap();
    assert_eq!(seal_calls.get(), 1);
    let requests = remote.requests;
    for permission in [ExportPermission::Denied, ExportPermission::Unknown] {
        assert_eq!(
            worker.publish(&mut remote, &Policy(permission), budget),
            Err(Error::ExportDenied)
        );
        assert_eq!(remote.requests, requests);
        assert_eq!(worker.status().unwrap().pending_job, Some(job));
    }
    assert_eq!(worker.publish(&mut remote, &GRANT, budget), Ok(Some(job)));
}

#[test]
fn pending_202_and_lost_manifest_ack_resume_same_durable_job_without_overwriting() {
    let directory = tempfile::tempdir().unwrap();
    let cancelled = AtomicBool::new(false);
    let budget = budget(&cancelled);
    let meta = metadata(0, 10);
    let mut remote = Remote::new();
    let job = {
        let mut worker = worker(&directory);
        let segment = sealed(&directory, &meta, 100, budget);
        assert_eq!(
            segment.object(),
            sealed(&directory, &meta, 100, budget).object()
        );
        worker
            .prepare(&mut remote, &GRANT, vec![segment], budget)
            .unwrap()
    };
    remote.delayed_upload = true;
    {
        let mut worker = worker(&directory);
        assert_eq!(
            worker.publish(&mut remote, &GRANT, budget),
            Err(Error::Verifying)
        );
        assert_eq!(worker.status().unwrap().verified_local_ack, None);
        assert_eq!(remote.puts.len(), 1);
        assert!(remote.objects.is_empty());
    }
    remote.objects.extend(remote.invisible.drain());
    remote.lose_manifest_reply = true;
    {
        let mut worker = worker(&directory);
        assert_eq!(
            worker.publish(&mut remote, &GRANT, budget),
            Err(Error::Transient)
        );
        assert_eq!(worker.status().unwrap().pending_job, Some(job));
        assert!(matches!(
            remote.puts.as_slice(),
            [
                ObjectKey::Segment(_),
                ObjectKey::Index(_),
                ObjectKey::Manifest { generation: 1, .. }
            ]
        ));
    }
    let mut worker = worker(&directory);
    assert_eq!(worker.publish(&mut remote, &GRANT, budget), Ok(Some(job)));
    assert_eq!(worker.status().unwrap().verified_local_ack, Some(job));
    assert_eq!(worker.status().unwrap().pending_bytes, 0);
    assert_eq!(worker.publish(&mut remote, &GRANT, budget), Ok(None));
    assert_eq!(remote.puts.len(), 3);
}

#[test]
fn immutable_conflict_requires_matching_size_and_hash_before_publication() {
    for same in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let cancelled = AtomicBool::new(false);
        let budget = budget(&cancelled);
        let mut remote = Remote::new();
        let mut worker = worker(&directory);
        let segment = sealed(&directory, &metadata(0, 10), 100, budget);
        let object = segment.object();
        let source = if same {
            let other = tempfile::tempdir().unwrap();
            let mut reference = Remote::new();
            append(
                &other,
                &mut self::worker(&other),
                &mut reference,
                &metadata(0, 10),
                100,
                budget,
            );
            reference
                .objects
                .remove(&ObjectKey::Segment(object.hash))
                .unwrap()
        } else {
            vec![1; object.encoded_bytes as usize]
        };
        remote.conflicting_upload = Some(source);
        let job = worker
            .prepare(&mut remote, &GRANT, vec![segment], budget)
            .unwrap();
        let result = worker.publish(&mut remote, &GRANT, budget);
        if same {
            assert_eq!(result, Ok(Some(job)));
        } else {
            assert_eq!(result, Err(Error::Integrity));
            assert_eq!(remote.puts, [ObjectKey::Segment(object.hash)]);
        }
    }
}

#[test]
fn cold_device_continues_full_catalog_restores_window_and_retains_correction_lineage() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let cancelled = AtomicBool::new(false);
    let budget = budget(&cancelled);
    let mut remote = Remote::new();
    let old = metadata(0, 10);
    let (original, job1) = append(&first, &mut worker(&first), &mut remote, &old, 100, budget);
    let (_, job2) = append(
        &second,
        &mut worker(&second),
        &mut remote,
        &metadata(10, 20),
        200,
        budget,
    );
    let correction = SegmentMeta {
        revision: 1,
        supersedes: Some(original.hash),
        ..old.clone()
    };
    let (_, job3) = append(
        &second,
        &mut worker(&second),
        &mut remote,
        &correction,
        300,
        budget,
    );
    assert_eq!(
        (job1.generation, job2.generation, job3.generation),
        (1, 2, 3)
    );
    let (distant, job4) = append(
        &second,
        &mut worker(&second),
        &mut remote,
        &metadata(30, 40),
        400,
        budget,
    );
    let mut sink = Sink::default();
    remote.gets.clear();
    assert_eq!(
        worker(&first).restore(
            &mut remote,
            &series(),
            Window {
                from_ms: 1,
                to_ms: 12
            },
            &mut sink,
            budget
        ),
        Ok(Some(job4))
    );
    assert_eq!(
        sink.0
            .iter()
            .map(|(_, meta, rows)| (meta.revision, rows[0].scaled_value, rows[0].available_ms))
            .collect::<Vec<_>>(),
        [(0, 101, Some(1)), (1, 301, Some(1)), (0, 200, None)]
    );
    assert!(!remote.gets.contains(&ObjectKey::Segment(distant.hash)));
    assert!(remote
        .objects
        .contains_key(&ObjectKey::Segment(original.hash)));
    let mut wrong_series = series();
    wrong_series.units = component("USD");
    assert_eq!(
        worker(&first).restore(&mut remote, &wrong_series, old.range, &mut sink, budget),
        Err(Error::Missing)
    );
}

#[test]
fn missing_new_segment_falls_back_but_corrupt_required_objects_never_import() {
    let directory = tempfile::tempdir().unwrap();
    let cancelled = AtomicBool::new(false);
    let budget = budget(&cancelled);
    let mut remote = Remote::new();
    let mut worker = worker(&directory);
    let old_meta = metadata(0, 10);
    let (old, gen1) = append(&directory, &mut worker, &mut remote, &old_meta, 100, budget);
    let (added, gen2) = append(
        &directory,
        &mut worker,
        &mut remote,
        &metadata(10, 20),
        200,
        budget,
    );
    let window = Window {
        from_ms: 0,
        to_ms: 20,
    };
    remote.objects.remove(&ObjectKey::Segment(added.hash));
    let mut sink = Sink::default();
    assert_eq!(
        worker.restore(&mut remote, &series(), window, &mut sink, budget),
        Ok(Some(gen1))
    );
    assert_eq!(sink.0[0].0, old);
    remote
        .objects
        .get_mut(&ObjectKey::Segment(old.hash))
        .unwrap()[0] ^= 0x80;
    let mut sink = Sink::default();
    assert_eq!(
        worker.restore(&mut remote, &series(), window, &mut sink, budget),
        Err(Error::Integrity)
    );
    assert!(sink.0.is_empty());
    remote
        .objects
        .get_mut(&ObjectKey::Manifest {
            generation: 2,
            hash: gen2.hash,
        })
        .unwrap()[0] ^= 1;
    assert_eq!(
        worker.restore(&mut remote, &series(), window, &mut sink, budget),
        Err(Error::Integrity)
    );
    assert_eq!(
        worker.verify_restorable(&mut remote, old, &old_meta, budget),
        Err(Error::Integrity)
    );
}

#[test]
fn typed_transport_failures_and_cancel_preserve_job_and_account_isolation() {
    let directory = tempfile::tempdir().unwrap();
    let cancelled = AtomicBool::new(false);
    let budget = budget(&cancelled);
    let mut remote = Remote::new();
    let mut worker = worker(&directory);
    let job = worker
        .prepare(
            &mut remote,
            &GRANT,
            vec![sealed(&directory, &metadata(0, 10), 100, budget)],
            budget,
        )
        .unwrap();
    for error in [
        Error::RateLimited,
        Error::Locked,
        Error::Quota,
        Error::HrefExpired,
    ] {
        remote.statuses.push(error);
        assert_eq!(worker.publish(&mut remote, &GRANT, budget), Err(error));
        assert_eq!(worker.status().unwrap().pending_job, Some(job));
        drop(worker);
        worker = self::worker(&directory);
        assert_eq!(worker.status().unwrap().pending_job, Some(job));
    }
    cancelled.store(true, std::sync::atomic::Ordering::Release);
    assert_eq!(
        worker.publish(&mut remote, &GRANT, budget),
        Err(Error::Cancelled)
    );
    cancelled.store(false, std::sync::atomic::Ordering::Release);
    drop(worker);
    worker = self::worker(&directory);
    assert_eq!(worker.status().unwrap().pending_job, Some(job));
    remote.id.account = component("other-account");
    assert_eq!(
        worker.publish(&mut remote, &GRANT, budget),
        Err(Error::WrongAccount)
    );
    assert!(matches!(
        ArchiveWorker::open(
            &directory.path().join("jobs.sqlite"),
            directory.path(),
            remote.id.clone()
        ),
        Err(Error::WrongAccount)
    ));
    remote.id = identity();
    assert_eq!(worker.publish(&mut remote, &GRANT, budget), Ok(Some(job)));
}

#[test]
fn non_range_partial_upload_restarts_from_durable_blob_with_bounded_reads() {
    use sha2::{Digest as _, Sha256};
    let directory = tempfile::tempdir().unwrap();
    let cancelled = AtomicBool::new(false);
    let budget = budget(&cancelled);
    let mut remote = Remote::new();
    let mut worker = worker(&directory);
    let segment = sealed(&directory, &metadata(0, 10), 123, budget);
    let object = segment.object();
    assert!(object.encoded_bytes > 1024);
    let job = worker
        .prepare(&mut remote, &GRANT, vec![segment], budget)
        .unwrap();
    remote.fail_after_partial_segment = true;
    assert_eq!(
        worker.publish(&mut remote, &GRANT, budget),
        Err(Error::HrefExpired)
    );
    assert_eq!(worker.status().unwrap().pending_job, Some(job));
    assert!(!remote
        .objects
        .contains_key(&ObjectKey::Segment(object.hash)));
    drop(worker);
    let mut worker = self::worker(&directory);
    assert_eq!(worker.status().unwrap().pending_job, Some(job));
    assert_eq!(worker.publish(&mut remote, &GRANT, budget), Ok(Some(job)));
    assert_eq!(remote.segment_starts.len(), 2);
    assert_eq!(remote.segment_starts[0], b"SQLite format 3\0");
    assert_eq!(remote.segment_starts[1], remote.segment_starts[0]);
    assert_eq!(remote.max_read_buffer, BUFFER_BYTES);
    let uploaded = &remote.objects[&ObjectKey::Segment(object.hash)];
    assert_eq!(uploaded.len() as u64, object.encoded_bytes);
    assert_eq!(Digest(Sha256::digest(uploaded).into()), object.hash);
}

#[test]
fn non_range_interrupted_readback_restarts_without_reupload_or_losing_job() {
    let directory = tempfile::tempdir().unwrap();
    let cancelled = AtomicBool::new(false);
    let budget = budget(&cancelled);
    let mut remote = Remote::new();
    let mut worker = worker(&directory);
    let segment = sealed(&directory, &metadata(0, 10), 123, budget);
    let object = segment.object();
    let job = worker
        .prepare(&mut remote, &GRANT, vec![segment], budget)
        .unwrap();
    remote.fail_after_partial_get = true;
    assert_eq!(
        worker.publish(&mut remote, &GRANT, budget),
        Err(Error::Transient)
    );
    assert_eq!(worker.status().unwrap().pending_job, Some(job));
    assert!(remote
        .objects
        .contains_key(&ObjectKey::Segment(object.hash)));
    drop(worker);
    let mut worker = self::worker(&directory);
    assert_eq!(worker.publish(&mut remote, &GRANT, budget), Ok(Some(job)));
    assert_eq!(remote.segment_get_starts.len(), 2);
    assert_eq!(remote.segment_get_starts[0], b"SQLite format 3\0");
    assert_eq!(remote.segment_get_starts[1], remote.segment_get_starts[0]);
    assert!(remote.max_write_buffer <= BUFFER_BYTES);
    assert_eq!(
        remote
            .puts
            .iter()
            .filter(|key| **key == ObjectKey::Segment(object.hash))
            .count(),
        1
    );
}

#[test]
fn full_catalog_pages_round_trip_with_bounded_cache_and_metadata() {
    let directory = tempfile::tempdir().unwrap();
    let cancelled = AtomicBool::new(false);
    let budget = budget(&cancelled);
    let mut remote = Remote::new();
    let mut worker = worker(&directory);
    let mut expected = Vec::new();
    let mut last = None;
    for i in 0..8 {
        let mut meta = metadata(i * 10, i * 10 + 10);
        meta.gaps = vec![Window {
            from_ms: i * 10 + 5,
            to_ms: i * 10 + 6,
        }];
        let (object, job) = append(&directory, &mut worker, &mut remote, &meta, 100 + i, budget);
        expected.push((object, meta));
        last = Some(job);
        if i == 2 {
            remote.gets.clear();
            worker
                .restore(
                    &mut remote,
                    &series(),
                    Window {
                        from_ms: 0,
                        to_ms: 30,
                    },
                    &mut Sink::default(),
                    budget,
                )
                .unwrap();
            assert_eq!(
                remote
                    .gets
                    .iter()
                    .filter(|key| matches!(key, ObjectKey::Index(_)))
                    .count(),
                3
            );
        }
    }
    let last = last.unwrap();
    let root = &remote.objects[&ObjectKey::Manifest {
        generation: last.generation,
        hash: last.hash,
    }];
    let json: serde_json::Value = serde_json::from_slice(root).unwrap();
    assert_eq!(json["schema"], 1);
    assert_eq!(json["codec"], "sqlite-history-v1");
    assert_eq!(json["account"], identity().account.as_str());
    assert_eq!(json["dataset"], identity().dataset.as_str());
    assert_eq!(json["pages"].as_array().unwrap().len(), 8);
    assert_eq!(
        json["time_semantics"],
        "utc-epoch-ms:event/received/available-null-unknown"
    );
    remote.gets.clear();
    let mut sink = Sink::default();
    assert_eq!(
        worker.restore(
            &mut remote,
            &series(),
            Window {
                from_ms: 0,
                to_ms: 80
            },
            &mut sink,
            budget
        ),
        Ok(Some(last))
    );
    assert_eq!(sink.0.len(), expected.len());
    for ((object, meta, rows), (expected_object, expected_meta)) in sink.0.iter().zip(expected) {
        assert_eq!((*object, meta), (expected_object, &expected_meta));
        assert_eq!(rows[0].available_ms, None);
        assert_eq!(rows[1].available_ms, Some(rows[1].event_ms));
    }
    let page_reads = remote
        .gets
        .iter()
        .filter(|key| matches!(key, ObjectKey::Index(_)))
        .count();
    assert_eq!(page_reads, 16); // two sweeps of eight pages, four-entry LRU
}

#[test]
fn segment_interval_and_record_limits_hold_on_streaming_seal() {
    struct Generated {
        next: u32,
        count: u32,
    }
    impl HistorySnapshot for Generated {
        fn next_row(&mut self) -> Result<Option<HistoryRow>> {
            if self.next == self.count {
                return Ok(None);
            }
            let event_ms = i64::from(self.next);
            self.next += 1;
            Ok(Some(HistoryRow {
                event_ms,
                received_ms: event_ms + 1,
                available_ms: None,
                scaled_value: event_ms,
            }))
        }
    }
    let directory = tempfile::tempdir().unwrap();
    let cancelled = AtomicBool::new(false);
    let budget = budget(&cancelled);
    let mut meta = metadata(0, MAX_SEGMENT_SPAN_MS);
    meta.records = MAX_RECORDS;
    assert!(seal(
        directory.path(),
        &GRANT,
        &meta,
        &mut Generated {
            next: 0,
            count: MAX_RECORDS
        },
        budget
    )
    .is_ok());
    assert!(matches!(
        seal(
            directory.path(),
            &GRANT,
            &meta,
            &mut Generated {
                next: 0,
                count: MAX_RECORDS + 1
            },
            budget
        ),
        Err(Error::InvalidMetadata)
    ));
    meta.records = MAX_RECORDS + 1;
    assert!(matches!(
        seal(
            directory.path(),
            &GRANT,
            &meta,
            &mut Generated { next: 0, count: 0 },
            budget
        ),
        Err(Error::InvalidMetadata)
    ));
    meta.records = 1;
    meta.range.to_ms = MAX_SEGMENT_SPAN_MS + 1;
    assert!(matches!(
        seal(
            directory.path(),
            &GRANT,
            &meta,
            &mut Generated { next: 0, count: 1 },
            budget
        ),
        Err(Error::InvalidMetadata)
    ));
    meta.range = Window {
        from_ms: i64::MIN,
        to_ms: i64::MAX,
    };
    assert!(matches!(
        seal(
            directory.path(),
            &GRANT,
            &meta,
            &mut Generated { next: 0, count: 1 },
            budget
        ),
        Err(Error::InvalidMetadata)
    ));
    meta.range = Window {
        from_ms: 0,
        to_ms: 1,
    };
    let mut at_end = Generated { next: 1, count: 2 };
    assert!(matches!(
        seal(directory.path(), &GRANT, &meta, &mut at_end, budget),
        Err(Error::InvalidMetadata)
    ));
}

#[test]
fn identical_sealed_batches_have_deterministic_index_and_manifest_hashes() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let cancelled = AtomicBool::new(false);
    let budget = budget(&cancelled);
    let mut left_remote = Remote::new();
    let mut right_remote = Remote::new();
    let left = vec![
        sealed(&a, &metadata(0, 10), 100, budget),
        sealed(&a, &metadata(10, 20), 200, budget),
    ];
    let right = vec![
        sealed(&b, &metadata(10, 20), 200, budget),
        sealed(&b, &metadata(0, 10), 100, budget),
    ];
    let mut left_worker = worker(&a);
    let mut right_worker = worker(&b);
    let left_job = left_worker
        .prepare(&mut left_remote, &GRANT, left, budget)
        .unwrap();
    let right_job = right_worker
        .prepare(&mut right_remote, &GRANT, right, budget)
        .unwrap();
    assert_eq!(left_job, right_job);
    left_worker
        .publish(&mut left_remote, &GRANT, budget)
        .unwrap();
    right_worker
        .publish(&mut right_remote, &GRANT, budget)
        .unwrap();
    assert_eq!(left_remote.objects, right_remote.objects);
}

#[test]
fn manifest_202_never_activates_until_visible_even_after_segments_are_present() {
    let directory = tempfile::tempdir().unwrap();
    let cancelled = AtomicBool::new(false);
    let budget = budget(&cancelled);
    let mut remote = Remote::new();
    let mut worker = worker(&directory);
    let (_, first) = append(
        &directory,
        &mut worker,
        &mut remote,
        &metadata(0, 10),
        100,
        budget,
    );
    let next = worker
        .prepare(
            &mut remote,
            &GRANT,
            vec![sealed(&directory, &metadata(10, 20), 200, budget)],
            budget,
        )
        .unwrap();
    remote.delayed_manifest = true;
    assert_eq!(
        worker.publish(&mut remote, &GRANT, budget),
        Err(Error::Verifying)
    );
    let window = Window {
        from_ms: 0,
        to_ms: 20,
    };
    assert_eq!(
        worker.restore(&mut remote, &series(), window, &mut Sink::default(), budget),
        Ok(Some(first))
    );
    assert_eq!(worker.status().unwrap().verified_local_ack, Some(first));
    remote.objects.extend(remote.invisible.drain());
    assert_eq!(worker.publish(&mut remote, &GRANT, budget), Ok(Some(next)));
    assert_eq!(
        worker.restore(&mut remote, &series(), window, &mut Sink::default(), budget),
        Ok(Some(next))
    );
}

#[test]
fn sequential_handoff_never_publishes_a_stale_pending_generation_over_a_verified_one() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let cancelled = AtomicBool::new(false);
    let budget = budget(&cancelled);
    let mut remote = Remote::new();
    let mut older_worker = worker(&first);
    let stale = older_worker
        .prepare(
            &mut remote,
            &GRANT,
            vec![sealed(&first, &metadata(0, 10), 100, budget)],
            budget,
        )
        .unwrap();
    let (_, committed) = append(
        &second,
        &mut worker(&second),
        &mut remote,
        &metadata(0, 10),
        200,
        budget,
    );
    assert_eq!(stale.generation, committed.generation);
    assert_ne!(stale.hash, committed.hash);
    assert_eq!(
        older_worker.publish(&mut remote, &GRANT, budget),
        Err(Error::Integrity)
    );
    assert_eq!(older_worker.status().unwrap().pending_job, Some(stale));
    assert_eq!(remote.puts.len(), 3);
}

#[test]
fn wal_snapshot_export_contains_point_in_time_history_only() {
    use rusqlite::{params, Connection, OpenFlags, Rows};

    const TOKEN: &str = "AT74-SYNTHETIC-NOT-A-CREDENTIAL";
    const OWNER: &str = "AT74-SYNTHETIC-LOCAL-OWNER";

    struct SqlSnapshot<'stmt>(Rows<'stmt>);

    impl HistorySnapshot for SqlSnapshot<'_> {
        fn next_row(&mut self) -> Result<Option<HistoryRow>> {
            Ok(self
                .0
                .next()
                .map_err(|_| Error::LocalIo)?
                .map(|row| HistoryRow {
                    event_ms: row.get(0).unwrap(),
                    received_ms: row.get(1).unwrap(),
                    available_ms: None,
                    scaled_value: row.get(2).unwrap(),
                }))
        }
    }

    let directory = tempfile::tempdir().unwrap();
    let cancelled = AtomicBool::new(false);
    let budget = budget(&cancelled);
    let path = directory.path().join("live.sqlite");
    let mut reader = Connection::open(&path).unwrap();
    reader
        .execute_batch(
            "PRAGMA journal_mode=WAL;
         CREATE TABLE local_history(t INTEGER PRIMARY KEY, received INTEGER, v INTEGER);
         INSERT INTO local_history VALUES (0,1,100),(1,2,200);
         CREATE TABLE runtime_only(token TEXT, owner TEXT);",
        )
        .unwrap();
    reader
        .execute(
            "INSERT INTO runtime_only VALUES (?1,?2)",
            params![TOKEN, OWNER],
        )
        .unwrap();
    let snapshot = reader.transaction().unwrap();
    let _: i64 = snapshot
        .query_row("SELECT count(*) FROM local_history", [], |row| row.get(0))
        .unwrap();
    let writer = Connection::open(&path).unwrap();
    writer
        .execute("UPDATE local_history SET v=900 WHERE t=0", [])
        .unwrap();
    for sidecar in ["live.sqlite-wal", "live.sqlite-shm"] {
        assert!(path.with_file_name(sidecar).is_file(), "{sidecar}");
    }
    assert_eq!(
        writer
            .query_row("SELECT v FROM local_history WHERE t=0", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        900
    );
    let mut query = snapshot
        .prepare("SELECT t,received,v FROM local_history ORDER BY t")
        .unwrap();
    let meta = metadata(0, 10);
    let segment = seal(
        directory.path(),
        &GRANT,
        &meta,
        &mut SqlSnapshot(query.query([]).unwrap()),
        budget,
    )
    .unwrap();
    let object = segment.object();
    let mut worker = worker(&directory);
    let mut remote = Remote::new();
    worker
        .prepare(&mut remote, &GRANT, vec![segment], budget)
        .unwrap();
    worker.publish(&mut remote, &GRANT, budget).unwrap();
    assert!(matches!(
        remote.puts.as_slice(),
        [
            ObjectKey::Segment(_),
            ObjectKey::Index(_),
            ObjectKey::Manifest { .. }
        ]
    ));
    for (key, bytes) in &remote.objects {
        for sentinel in [TOKEN, OWNER] {
            assert!(
                !bytes
                    .windows(sentinel.len())
                    .any(|w| w == sentinel.as_bytes()),
                "{key:?} contains local runtime state"
            );
        }
    }

    let bytes = &remote.objects[&ObjectKey::Segment(object.hash)];
    let exported_path = directory.path().join("exported.sqlite");
    std::fs::write(&exported_path, bytes).unwrap();
    let exported =
        Connection::open_with_flags(exported_path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    assert_eq!(
        exported
            .pragma_query_value(None, "journal_mode", |row| row.get::<_, String>(0))
            .unwrap(),
        "delete"
    );
    let mut sink = Sink::default();
    worker
        .restore(&mut remote, &series(), meta.range, &mut sink, budget)
        .unwrap();
    assert_eq!(
        sink.0[0]
            .2
            .iter()
            .map(|row| row.scaled_value)
            .collect::<Vec<_>>(),
        [100, 200]
    );
}

#[test]
fn restore_rejects_readdressed_segment_with_invalid_units_coverage_or_schema_before_import() {
    use rusqlite::Connection;
    use sha2::{Digest as _, Sha256};

    fn hash(bytes: &[u8]) -> Digest {
        Digest(Sha256::digest(bytes).into())
    }

    fn replace_reference(document: &[u8], original: &[u8], replacement: &[u8]) -> Vec<u8> {
        fn reference(bytes: &[u8]) -> String {
            format!(
                r#"{{"sha256":"{}","encoded_bytes":{}}}"#,
                hex::encode(hash(bytes).0),
                bytes.len()
            )
        }

        // Keep the emitted canonical JSON order; change only the content address.
        let document = std::str::from_utf8(document).unwrap();
        let original = reference(original);
        assert_eq!(document.matches(original.as_str()).count(), 1);
        document
            .replace(&original, &reference(replacement))
            .into_bytes()
    }

    let exporter = tempfile::tempdir().unwrap();
    let importer = tempfile::tempdir().unwrap();
    let cancelled = AtomicBool::new(false);
    let budget = budget(&cancelled);
    let mut remote = Remote::new();
    let mut writer = worker(&exporter);
    let (first, _) = append(
        &exporter,
        &mut writer,
        &mut remote,
        &metadata(0, 10),
        100,
        budget,
    );
    let (second, job) = append(
        &exporter,
        &mut writer,
        &mut remote,
        &metadata(10, 20),
        200,
        budget,
    );
    let first_key = ObjectKey::Segment(first.hash);
    let second_key = ObjectKey::Segment(second.hash);
    let index_key = *remote
        .puts
        .iter()
        .rev()
        .find(|key| matches!(key, ObjectKey::Index(_)))
        .unwrap();
    let manifest_key = ObjectKey::Manifest {
        generation: job.generation,
        hash: job.hash,
    };
    let window = Window {
        from_ms: 0,
        to_ms: 20,
    };
    let reader = worker(&importer);
    let mut sink = Sink::default();
    assert_eq!(
        reader.restore(&mut remote, &series(), window, &mut sink, budget),
        Ok(Some(job))
    );
    assert_eq!(
        sink.0
            .iter()
            .map(|(object, _, _)| *object)
            .collect::<Vec<_>>(),
        [first, second]
    );

    for (case, sql) in [
        ("units", "UPDATE history_meta SET body=CAST(json_set(CAST(body AS TEXT), '$.series.units', 'USD') AS BLOB)"),
        ("coverage", "UPDATE history SET event_ms=20 WHERE event_ms=11"),
        ("schema", "CREATE TABLE unexpected_runtime_owner(owner TEXT) STRICT"),
    ] {
        let source = &remote.objects[&second_key];
        let index = &remote.objects[&index_key];
        let manifest = &remote.objects[&manifest_key];
        let file = tempfile::NamedTempFile::new_in(importer.path()).unwrap();
        std::fs::write(file.path(), source).unwrap();
        let db = Connection::open(file.path()).unwrap();
        db.execute_batch(sql).unwrap();
        db.close().unwrap();
        let segment = std::fs::read(file.path()).unwrap();
        assert_ne!(&segment, source, "{case}");

        // A broken digest would mask the content check. Readdress the whole chain.
        let new_index = replace_reference(index, source, &segment);
        let new_manifest = replace_reference(manifest, index, &new_index);
        let new_segment_key = ObjectKey::Segment(hash(&segment));
        let mut tampered = Remote::new();
        tampered.objects.clone_from(&remote.objects);
        for key in [second_key, index_key, manifest_key] {
            tampered.objects.remove(&key).unwrap();
        }
        tampered.objects.insert(new_segment_key, segment);
        tampered.objects.insert(ObjectKey::Index(hash(&new_index)), new_index);
        tampered.objects.insert(
            ObjectKey::Manifest { generation: job.generation, hash: hash(&new_manifest) },
            new_manifest,
        );

        let mut sink = Sink::default();
        assert_eq!(
            reader.restore(&mut tampered, &series(), window, &mut sink, budget),
            Err(Error::Integrity),
            "{case}"
        );
        let segment_reads: Vec<_> = tampered.gets.iter().copied()
            .filter(|key| matches!(key, ObjectKey::Segment(_)))
            .collect();
        assert_eq!(segment_reads, [first_key, new_segment_key], "{case}");
        assert!(sink.0.is_empty(), "{case}: history was partially imported");
    }
}

fn input(object: ObjectRef, segment: &SegmentMeta, window: Window) -> CalculationInput {
    CalculationInput {
        archive: identity(),
        object,
        segment: segment.clone(),
        window,
    }
}

fn expiring(channel: &Component, age_ms: u64) -> RetentionPolicy {
    let mut policy = RetentionPolicy::default();
    policy.set(
        channel.clone(),
        ChannelRetention::EvictAfter(Duration::from_millis(age_ms)),
    );
    policy
}

#[test]
fn retention_replays_exact_revision_after_eviction_and_restore_and_persists_pins() {
    let directory = TempDir::new().unwrap();
    let path = directory.path().join("history.sqlite");
    let mut worker = worker(&directory);
    let mut remote = Remote::new();
    let cancelled = AtomicBool::new(false);
    let budget = budget(&cancelled);
    let mut ticks = metadata(100, 110);
    ticks.series.channel = component("ticks");
    let (old, _) = append(&directory, &mut worker, &mut remote, &ticks, 30, budget);
    let mut corrected = ticks.clone();
    corrected.revision = 1;
    corrected.supersedes = Some(old.hash);
    let (replacement, _) = append(&directory, &mut worker, &mut remote, &corrected, 90, budget);
    let candles = metadata(100, 110);
    let (bar, _) = append(&directory, &mut worker, &mut remote, &candles, 40, budget);
    let mut trades = candles.clone();
    trades.series.channel = component("other-trades");
    let (trade, _) = append(&directory, &mut worker, &mut remote, &trades, 50, budget);
    let target = input(old, &ticks, ticks.range);
    let newer = input(replacement, &corrected, corrected.range);
    let bar_input = input(bar, &candles, candles.range);
    let study = component("research-A");
    let second_study = component("research-B");
    let mut history = LocalHistory::open(&path, identity()).unwrap();

    for meta in [&ticks, &candles, &trades] {
        worker
            .restore(&mut remote, &meta.series, meta.range, &mut history, budget)
            .unwrap()
            .unwrap();
    }
    let raw = RawReplay::Exact(Source::two(100, 30).rows.collect());
    let corrected_raw = RawReplay::Exact(Source::two(100, 90).rows.collect());
    assert_eq!(history.replay(&target).unwrap(), raw);
    assert_eq!(history.replay(&newer).unwrap(), corrected_raw);
    let mut policy = expiring(&ticks.series.channel, 20);
    policy.set(candles.series.channel.clone(), ChannelRetention::Keep);

    let requests = remote.requests;
    for (object, now_ms) in [(old, 129), (bar, i64::MAX), (trade, i64::MAX)] {
        assert_eq!(
            history.evict(&worker, &mut remote, object, &policy, now_ms, budget),
            Ok(EvictionOutcome::Kept)
        );
    }
    let mut partial = target.clone();
    partial.window.to_ms = 101;
    history.pin(&study, &[partial, bar_input.clone()]).unwrap();
    history
        .pin(&second_study, std::slice::from_ref(&target))
        .unwrap();
    drop(history);
    let mut other_dataset = identity();
    other_dataset.dataset = component("different-dataset");
    assert!(matches!(
        LocalHistory::open(&path, other_dataset.clone()),
        Err(Error::WrongAccount)
    ));
    let mut unrelated =
        LocalHistory::open(&directory.path().join("unrelated.sqlite"), other_dataset).unwrap();
    assert_eq!(
        worker.restore(
            &mut remote,
            &ticks.series,
            ticks.range,
            &mut unrelated,
            budget
        ),
        Err(Error::WrongAccount)
    );
    let mut history = LocalHistory::open(&path, identity()).unwrap();
    assert_eq!(history.replay(&target).unwrap(), raw);
    history.unpin(&study).unwrap();
    assert_eq!(
        history.evict(&worker, &mut remote, old, &policy, 130, budget),
        Ok(EvictionOutcome::Pinned)
    );
    assert_eq!(remote.requests, requests);
    history.unpin(&second_study).unwrap();
    let writes = remote.puts.len();
    remote.gets.clear();
    assert_eq!(
        history.evict(&worker, &mut remote, old, &policy, 130, budget),
        Ok(EvictionOutcome::Evicted)
    );
    assert!(remote.gets.contains(&ObjectKey::Segment(old.hash)));
    assert!(!remote.gets.contains(&ObjectKey::Segment(replacement.hash)));
    assert_eq!(remote.puts.len(), writes);
    assert!(remote.objects.contains_key(&ObjectKey::Segment(old.hash)));
    assert_eq!(history.replay(&target).unwrap(), RawReplay::MissingRaw);
    assert_eq!(history.replay(&newer).unwrap(), corrected_raw);
    assert_eq!(
        history.replay(&bar_input).unwrap(),
        RawReplay::Exact(Source::two(100, 40).rows.collect())
    );
    assert_eq!(
        history.evict(&worker, &mut remote, old, &policy, 130, budget),
        Ok(EvictionOutcome::NotRetained)
    );
    assert_eq!(
        history.pin(&study, &[bar_input, target.clone()]),
        Err(Error::Missing)
    );
    policy.set(
        candles.series.channel.clone(),
        ChannelRetention::EvictAfter(Duration::ZERO),
    );
    assert_eq!(
        history.evict(&worker, &mut remote, bar, &policy, 130, budget),
        Ok(EvictionOutcome::Evicted) // A failed dataset pin did not leave a partial hold.
    );

    drop(history);
    let mut history = LocalHistory::open(&path, identity()).unwrap();
    assert_eq!(history.replay(&target).unwrap(), RawReplay::MissingRaw);
    worker
        .restore(
            &mut remote,
            &ticks.series,
            ticks.range,
            &mut history,
            budget,
        )
        .unwrap()
        .unwrap();
    assert_eq!(history.replay(&target).unwrap(), raw);
    assert_eq!(history.replay(&newer).unwrap(), corrected_raw);
}

#[test]
fn retention_keeps_rows_after_cloud_removal_change_cancellation_and_pin_race() {
    use std::sync::atomic::Ordering;
    use std::sync::Arc;

    let directory = TempDir::new().unwrap();
    let path = directory.path().join("history.sqlite");
    let mut worker = worker(&directory);
    let mut remote = Remote::new();
    let cancelled = Arc::new(AtomicBool::new(false));
    let budget = budget(&cancelled);
    let meta = metadata(0, 10);
    let (object, published) = append(&directory, &mut worker, &mut remote, &meta, 7, budget);
    let target = input(object, &meta, meta.range);
    let policy = expiring(&meta.series.channel, 0);
    let key = ObjectKey::Segment(object.hash);
    let mut history = LocalHistory::open(&path, identity()).unwrap();
    worker
        .restore(&mut remote, &meta.series, meta.range, &mut history, budget)
        .unwrap()
        .unwrap();
    let original = remote.objects.remove(&key).unwrap();
    let raw = RawReplay::Exact(Source::two(0, 7).rows.collect());
    assert_eq!(history.replay(&target).unwrap(), raw);
    assert_eq!(
        history.evict(&worker, &mut remote, object, &policy, 10, budget),
        Err(Error::Verifying)
    );
    assert_eq!(history.replay(&target).unwrap(), raw);

    let mut changed = original.clone();
    changed[0] ^= 1;
    remote.objects.insert(key, changed);
    assert_eq!(
        history.evict(&worker, &mut remote, object, &policy, 10, budget),
        Err(Error::Integrity)
    );
    assert_eq!(history.replay(&target).unwrap(), raw);

    remote.objects.insert(key, original.clone());
    remote.after_get = Some((
        key,
        Box::new(move |r| {
            r.objects.remove(&key).unwrap();
        }),
    ));
    assert_eq!(
        history.evict(&worker, &mut remote, object, &policy, 10, budget),
        Err(Error::Verifying)
    );
    assert_eq!(history.replay(&target).unwrap(), raw);

    remote.objects.insert(key, original);
    let catalog_key = ObjectKey::Manifest {
        generation: published.generation,
        hash: published.hash,
    };
    let catalog = remote.objects[&catalog_key].clone();
    remote.after_get = Some((
        key,
        Box::new(move |r| {
            r.objects.remove(&catalog_key).unwrap();
        }),
    ));
    assert_eq!(
        history.evict(&worker, &mut remote, object, &policy, 10, budget),
        Err(Error::Missing)
    );
    assert_eq!(history.replay(&target).unwrap(), raw);
    remote.objects.insert(catalog_key, catalog);

    let signal = Arc::clone(&cancelled);
    remote.after_get = Some((
        key,
        Box::new(move |_| signal.store(true, Ordering::Release)),
    ));
    assert_eq!(
        history.evict(&worker, &mut remote, object, &policy, 10, budget),
        Err(Error::Cancelled)
    );
    assert_eq!(history.replay(&target).unwrap(), raw);
    cancelled.store(false, Ordering::Release);

    let study = component("pin-during-readback");
    let (race_path, race_input, race_study) = (path.clone(), target.clone(), study.clone());
    remote.after_get = Some((
        key,
        Box::new(move |_| {
            // A real write must succeed while the network runs, not wait on a retention write lock.
            let mut other_handle = LocalHistory::open(&race_path, identity()).unwrap();
            other_handle.pin(&race_study, &[race_input]).unwrap();
        }),
    ));
    assert_eq!(
        history.evict(&worker, &mut remote, object, &policy, 10, budget),
        Ok(EvictionOutcome::Pinned)
    );
    assert_eq!(history.replay(&target).unwrap(), raw);
    history.unpin(&study).unwrap();
    assert_eq!(
        history.evict(&worker, &mut remote, object, &policy, 10, budget),
        Ok(EvictionOutcome::Evicted)
    );
    assert_eq!(history.replay(&target).unwrap(), RawReplay::MissingRaw);
}

#[test]
fn retention_merges_verified_windows_but_rejects_local_rows_not_recoverable_from_cloud() {
    let directory = TempDir::new().unwrap();
    let path = directory.path().join("history.sqlite");
    let mut worker = worker(&directory);
    let mut remote = Remote::new();
    let cancelled = AtomicBool::new(false);
    let budget = budget(&cancelled);
    let mut meta = metadata(0, 10);
    meta.gaps = vec![Window {
        from_ms: 4,
        to_ms: 5,
    }];
    let (object, _) = append(&directory, &mut worker, &mut remote, &meta, 7, budget);
    let mut history = LocalHistory::open(&path, identity()).unwrap();
    let first = Window {
        from_ms: 0,
        to_ms: 1,
    };
    let continuous = Window {
        from_ms: 0,
        to_ms: 4,
    };
    let second = Window {
        from_ms: 1,
        to_ms: 4,
    };
    let target = input(object, &meta, continuous);
    let policy = expiring(&meta.series.channel, 0);
    let replay = RawReplay::Exact(Source::two(0, 7).rows.collect());
    worker
        .restore(&mut remote, &meta.series, first, &mut history, budget)
        .unwrap();
    assert_eq!(history.replay(&target).unwrap(), RawReplay::MissingRaw);

    let changed = Source::two(0, 8).rows.collect::<Vec<_>>();
    assert_eq!(
        history.import_verified(object, &meta, continuous, &changed),
        Err(Error::Integrity)
    );
    assert_eq!(history.replay(&target).unwrap(), RawReplay::MissingRaw);

    // Coverage changed during read-back; the transaction must not delete the new state.
    let race_path = path.clone();
    let race_meta = meta.clone();
    remote.after_get = Some((
        ObjectKey::Segment(object.hash),
        Box::new(move |_| {
            let mut other = LocalHistory::open(&race_path, identity()).unwrap();
            let rows = Source::two(0, 7).rows.collect::<Vec<_>>();
            other
                .import_verified(object, &race_meta, second, &rows[1..])
                .unwrap();
        }),
    ));
    assert_eq!(
        history.evict(&worker, &mut remote, object, &policy, 10, budget),
        Err(Error::Busy)
    );
    assert_eq!(history.replay(&target).unwrap(), replay);
    assert_eq!(
        history.replay(&input(object, &meta, meta.range)).unwrap(),
        RawReplay::MissingRaw
    );
    worker
        .restore(&mut remote, &meta.series, meta.range, &mut history, budget)
        .unwrap();
    assert_eq!(
        history.replay(&input(object, &meta, meta.range)).unwrap(),
        RawReplay::MissingRaw // The archive explicitly records a gap, not exact raw coverage.
    );

    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute("UPDATE history SET available_ms=99 WHERE event_ms=1", [])
        .unwrap();
    let bad_local = history.replay(&target).unwrap();
    assert_ne!(bad_local, replay);
    // A valid download of the same key and metadata is not sufficient if these local rows
    // differ. The exact rows we would delete must be reproducible from that download.
    assert_eq!(
        worker.verify_restorable(&mut remote, object, &meta, budget),
        Ok(())
    );
    assert_eq!(
        history.evict(&worker, &mut remote, object, &policy, 10, budget),
        Err(Error::Integrity)
    );
    assert_eq!(history.replay(&target).unwrap(), bad_local);
    db.execute("UPDATE history SET available_ms=1 WHERE event_ms=1", [])
        .unwrap();
    assert_eq!(history.replay(&target).unwrap(), replay);
    assert_eq!(
        history.evict(&worker, &mut remote, object, &policy, 10, budget),
        Ok(EvictionOutcome::Evicted)
    );
    assert_eq!(history.replay(&target).unwrap(), RawReplay::MissingRaw);
}
