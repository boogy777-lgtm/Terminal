//! Local SQLite archive scaling profile. Run with `--release`; no network or credentials.
//! DiskStore retains only fixed counters and a generation watermark, never objects or a
//! catalog in RAM. The restore sink validates/aggregates borrowed rows with constant state.
//! The fixture ceiling is a regression test, not a worst-case bound for other payload shapes.

#[path = "../../../../TESTS/performance/meter.rs"]
mod meter;

use meter::Counts;
use std::{
    fmt, fs,
    fs::File,
    io::{self, Read, Write},
    mem,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use tempfile::NamedTempFile;
use terminal_application::archive::{
    ArchiveId, ArchiveStore, Budget, Component, Digest, Error, ExportPermission, ExportPolicy,
    HistoryImport, HistoryRow, HistorySnapshot, ObjectKey, ObjectRef, Put, Result, SegmentMeta,
    SeriesIdentity, Window, BUFFER_BYTES, MAX_BATCH_SEGMENTS, MAX_DOCUMENT_BYTES,
    MAX_MANIFEST_PAGES, MAX_PAGE_ENTRIES, MAX_RECORDS,
};
use terminal_archive_yandex::{seal, ArchiveWorker, Published};

const VOLUMES: [u64; 3] = [1, 10, 100];
const GROUP: u64 = 32;
const ROWS: u32 = 4096;
const START: i64 = 1_700_000_000_000;
const STEP: i64 = 1000;
const BASE_VALUE: i64 = 10_000_000;
const CANCEL_ATTEMPTS: u32 = 8;

// 160 KiB for one 4096-row decoded segment on this target, two levels of bounded
// catalog documents/metadata, a batch of at most 32 entries, and transfer/serde
// headroom. The fixture uses 32 entries per page and no corrections or gap lists.
// 512 KiB is below even the inline array of 3200 typed catalog entries. We also
// cap growth across checkpoints: root bytes/refs may grow, to MAX_MANIFEST_PAGES,
// but page and segment working sets do not grow with history.
const HEAP_LIMIT: usize = 512 * 1024;
const HEAP_GROWTH: usize = 128 * 1024;
const RETAINED_LIMIT: isize = 16 * 1024;

#[derive(Default)]
struct Traffic {
    files: u64,
    bytes: u64,
    gets: u64,
}

/// Private, single-writer fixture. Published files are immutable and generation
/// directories let discovery read only the requested page, without a directory sort.
struct DiskStore {
    id: ArchiveId,
    root: PathBuf,
    latest: u64,
    quota: u64,
    segment: Traffic,
    index: Traffic,
    manifest: Traffic,
    cancel_next_segment: bool,
    cancelled_after_bytes: usize,
}

impl DiskStore {
    fn new(root: PathBuf, id: ArchiveId) -> io::Result<Self> {
        for dir in ["segments", "index", "manifests"] {
            fs::create_dir_all(root.join(dir))?;
        }
        Ok(Self {
            id,
            root,
            latest: 0,
            quota: u64::MAX,
            segment: Traffic::default(),
            index: Traffic::default(),
            manifest: Traffic::default(),
            cancel_next_segment: false,
            cancelled_after_bytes: 0,
        })
    }

    fn generation_dir(&self, generation: u64) -> PathBuf {
        self.root
            .join("manifests")
            .join(format!("{generation:020}"))
    }

    fn path(&self, key: ObjectKey) -> PathBuf {
        let (dir, hash) = match key {
            ObjectKey::Segment(hash) => (self.root.join("segments"), hash),
            ObjectKey::Index(hash) => (self.root.join("index"), hash),
            ObjectKey::Manifest { generation, hash } => (self.generation_dir(generation), hash),
        };
        dir.join(hex::encode(hash.0))
    }

    fn traffic(&mut self, key: ObjectKey) -> &mut Traffic {
        match key {
            ObjectKey::Segment(_) => &mut self.segment,
            ObjectKey::Index(_) => &mut self.index,
            ObjectKey::Manifest { .. } => &mut self.manifest,
        }
    }

    fn bytes(&self) -> u64 {
        self.segment.bytes + self.index.bytes + self.manifest.bytes
    }
}

fn io_error(error: io::Error) -> Error {
    if error.kind() == io::ErrorKind::NotFound {
        Error::Missing
    } else {
        Error::LocalIo
    }
}

fn transfer(
    input: &mut dyn Read,
    output: &mut dyn Write,
    limit: u64,
    budget: Budget<'_>,
    mut after_chunk: impl FnMut(usize),
) -> Result<u64> {
    let mut buffer = [0; BUFFER_BYTES];
    let mut total = 0;
    loop {
        budget.check()?;
        let n = input.read(&mut buffer).map_err(io_error)?;
        if n == 0 {
            return Ok(total);
        }
        total += n as u64;
        if total > limit {
            return Err(Error::Limit);
        }
        output.write_all(&buffer[..n]).map_err(io_error)?;
        after_chunk(n);
    }
}

impl ArchiveStore for DiskStore {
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
        budget.check()?;
        let path = self.path(key);
        if fs::exists(&path).map_err(io_error)? {
            return Ok(Put::AlreadyExists);
        }
        if size > self.quota.saturating_sub(self.bytes()) {
            return Err(Error::Quota);
        }
        let parent = path.parent().expect("object directory");
        if let ObjectKey::Manifest { generation, .. } = key {
            if generation != self.latest + 1 {
                return Err(Error::Integrity);
            }
            fs::create_dir_all(parent).map_err(io_error)?;
        }
        let mut file = NamedTempFile::new_in(parent).map_err(io_error)?;
        if transfer(input, file.as_file_mut(), size, budget, |_| {})? != size {
            return Err(Error::Integrity);
        }
        file.persist_noclobber(path)
            .map_err(|e| io_error(e.error))?;
        if let ObjectKey::Manifest { generation, .. } = key {
            self.latest = generation;
        }
        let traffic = self.traffic(key);
        traffic.bytes += size;
        traffic.files += 1;
        Ok(Put::Created)
    }

    fn get(
        &mut self,
        key: ObjectKey,
        limit: u64,
        output: &mut dyn Write,
        budget: Budget<'_>,
    ) -> Result<u64> {
        budget.check()?;
        let mut input = File::open(self.path(key)).map_err(io_error)?;
        self.traffic(key).gets += 1;
        let mut cancel =
            matches!(key, ObjectKey::Segment(_)) && mem::take(&mut self.cancel_next_segment);
        transfer(&mut input, output, limit, budget, |n| {
            if mem::take(&mut cancel) {
                self.cancelled_after_bytes = n;
                budget.cancelled.store(true, Ordering::Release);
            }
        })
    }

    fn size(&mut self, key: ObjectKey, budget: Budget<'_>) -> Result<u64> {
        budget.check()?;
        Ok(fs::metadata(self.path(key)).map_err(io_error)?.len())
    }

    fn manifests(&mut self, offset: u32, limit: u32, budget: Budget<'_>) -> Result<Vec<ObjectKey>> {
        let newest = self.latest.saturating_sub(u64::from(offset));
        (1..=newest)
            .rev()
            .take(limit as usize)
            .map(|generation| {
                budget.check()?;
                let mut entries =
                    fs::read_dir(self.generation_dir(generation)).map_err(io_error)?;
                let name = entries
                    .next()
                    .ok_or(Error::Integrity)?
                    .map_err(io_error)?
                    .file_name();
                let mut hash = [0; 32];
                hex::decode_to_slice(name.to_str().ok_or(Error::Integrity)?, &mut hash)
                    .map_err(|_| Error::Integrity)?;
                Ok(ObjectKey::Manifest {
                    generation,
                    hash: Digest(hash),
                })
            })
            .collect()
    }
}

struct Allow;

impl ExportPolicy for Allow {
    fn cloud_export(&self, _: &SeriesIdentity) -> ExportPermission {
        ExportPermission::Granted
    }
}

fn component(value: &str) -> Component {
    Component::new(value).expect("fixture identifier")
}

fn series() -> SeriesIdentity {
    SeriesIdentity {
        id: component("profile"),
        venue: component("fixture"),
        board: component("board"),
        product: component("history"),
        provider: component("profile"),
        route_epoch: 1,
        channel: component("last"),
        resolution: component("1s"),
        price_basis: component("trade"),
        adjustment: component("none"),
        units: component("units"),
        scale: 4,
        calendar_revision: component("v1"),
        normalizer_revision: component("v1"),
    }
}

fn start(segment: u64) -> i64 {
    START + segment as i64 * i64::from(ROWS) * STEP
}

struct Source {
    next: i64,
    end: i64,
}

impl HistorySnapshot for Source {
    fn next_row(&mut self) -> Result<Option<HistoryRow>> {
        if self.next == self.end {
            return Ok(None);
        }
        let event_ms = self.next;
        self.next += STEP;
        let index = (event_ms - START) / STEP;
        Ok(Some(HistoryRow {
            event_ms,
            received_ms: event_ms + 25,
            available_ms: (index % 2 == 0).then_some(event_ms + 50),
            scaled_value: BASE_VALUE + index,
        }))
    }
}

#[derive(Default)]
struct Check {
    calls: u64,
    count: i64,
    sum: i64,
}

impl HistoryImport for Check {
    fn import_verified(
        &mut self,
        _: ObjectRef,
        meta: &SegmentMeta,
        requested: Window,
        rows: &[HistoryRow],
    ) -> Result<()> {
        self.calls += 1;
        assert_eq!(meta.records, ROWS);
        assert_eq!(
            meta.range.to_ms - meta.range.from_ms,
            i64::from(ROWS) * STEP
        );
        let expected_from = requested.from_ms.max(meta.range.from_ms);
        let expected_to = requested.to_ms.min(meta.range.to_ms);
        assert_eq!(expected_from, requested.from_ms + self.count * STEP);
        assert_eq!(rows.len() as i64, (expected_to - expected_from) / STEP);
        for row in rows {
            let event = requested.from_ms + self.count * STEP;
            assert_eq!(row.event_ms, event);
            assert_eq!(row.received_ms, event + 25);
            assert_eq!(
                row.available_ms,
                (event % (2 * STEP) == 0).then_some(event + 50)
            );
            self.count += 1;
            self.sum += row.scaled_value;
        }
        Ok(())
    }
}

impl Check {
    fn verify(&self, window: Window, segments: u64) {
        let n = (window.to_ms - window.from_ms) / STEP;
        let first = BASE_VALUE + (window.from_ms - START) / STEP;
        assert_eq!(self.calls, segments);
        assert_eq!(self.count, n);
        assert_eq!(self.sum, n * (2 * first + n - 1) / 2);
    }
}

fn budget(cancelled: &AtomicBool) -> Budget<'_> {
    Budget {
        deadline: Instant::now() + Duration::from_secs(120),
        cancelled,
    }
}

#[derive(Clone, Copy)]
struct Sample {
    elapsed: Duration,
    peak: usize,
    retained: isize,
}

impl fmt::Display for Sample {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            out,
            "{:.3}ms peak={}B retained={:+}B",
            self.elapsed.as_secs_f64() * 1000.0,
            self.peak,
            self.retained
        )
    }
}

fn measured<T>(op: impl FnOnce() -> T) -> (T, Sample) {
    let base = Counts::begin_peak();
    let start = Instant::now();
    let result = op();
    let sample = Sample {
        elapsed: start.elapsed(),
        peak: base.peak_since(),
        retained: base.since().retained_delta,
    };
    assert!(sample.peak <= HEAP_LIMIT, "{sample}");
    (result, sample)
}

fn empty(directory: &Path) -> bool {
    fs::read_dir(directory)
        .expect("scratch directory")
        .next()
        .is_none()
}

fn restore_profile(
    reader: &ArchiveWorker,
    store: &mut DiskStore,
    series: &SeriesIdentity,
    scratch: &Path,
    job: Published,
    cancelled: &AtomicBool,
) -> Result<usize> {
    let last_group = (job.generation - 1) * GROUP;
    let boundary = start(last_group.max(1));
    let oldest = Window {
        from_ms: START + 17 * STEP,
        to_ms: START + 53 * STEP,
    };
    let edge = Window {
        from_ms: boundary - 7 * STEP,
        to_ms: boundary + 11 * STEP,
    };
    let tail = Window {
        from_ms: start(last_group),
        to_ms: start(last_group + GROUP),
    };
    let before = Counts::read();
    let (_, cancellations) = measured(|| {
        for _ in 0..CANCEL_ATTEMPTS {
            store.cancel_next_segment = true;
            store.cancelled_after_bytes = 0;
            let mut sink = Check::default();
            assert_eq!(
                reader.restore(store, series, tail, &mut sink, budget(cancelled)),
                Err(Error::Cancelled)
            );
            assert!(cancelled.swap(false, Ordering::AcqRel));
            assert_eq!(store.cancelled_after_bytes, BUFFER_BYTES);
            assert_eq!(sink.calls, 0);
            assert!(empty(scratch));
        }
    });
    assert!(
        cancellations.retained.abs() <= RETAINED_LIMIT,
        "{cancellations}"
    );
    let mut max_peak = cancellations.peak;
    let mut results = [(cancellations, 0, 0); 3];
    for (out, (window, segments, pages)) in results.iter_mut().zip([
        (oldest, 1, 1),
        (edge, 2, if last_group == 0 { 1 } else { 2 }),
        (tail, GROUP, 1),
    ]) {
        let mut sink = Check::default();
        let (indexes, segment_reads) = (store.index.gets, store.segment.gets);
        let (result, sample) =
            measured(|| reader.restore(store, series, window, &mut sink, budget(cancelled)));
        assert_eq!(result?, Some(job));
        sink.verify(window, segments);
        assert_eq!(store.index.gets - indexes, pages); // Discover and select share the verified page cache.
        assert_eq!(store.segment.gets - segment_reads, segments);
        assert!(empty(scratch));
        assert!(sample.retained.abs() <= RETAINED_LIMIT, "{sample}");
        max_peak = max_peak.max(sample.peak);
        *out = (sample, sink.count, sink.sum);
    }
    let net = before.since().retained_delta;
    assert!(net.abs() <= RETAINED_LIMIT, "restore net {net}B");
    println!("  cancellation x{CANCEL_ATTEMPTS} after {BUFFER_BYTES}B: {cancellations}");
    for (label, (sample, rows, sum)) in ["oldest", "page edge", "tail group"]
        .into_iter()
        .zip(results)
    {
        println!("  restore {label}: {sample} rows={rows} sum={sum}");
    }
    println!("  restore sequence net={net:+}B");
    Ok(max_peak)
}

fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let end = args
        .next()
        .map(|value| value.parse())
        .transpose()?
        .unwrap_or(VOLUMES[2]);
    if !VOLUMES.contains(&end) || args.next().is_some() {
        return Err("expected an optional final scale: 1, 10 or 100".into());
    }
    const {
        assert!(VOLUMES[2] as usize <= MAX_MANIFEST_PAGES);
        assert!(GROUP as usize <= MAX_BATCH_SEGMENTS);
        assert!(GROUP as usize <= MAX_PAGE_ENTRIES);
        assert!(ROWS <= MAX_RECORDS);
        assert!(
            VOLUMES[2] as usize * GROUP as usize * mem::size_of::<(ObjectRef, SegmentMeta)>()
                > HEAP_LIMIT
        );
    }
    let root = tempfile::tempdir()?;
    let id = ArchiveId {
        account: component("profile"),
        dataset: component("history"),
    };
    let mut store = DiskStore::new(root.path().join("remote"), id.clone())?;
    let scratch = root.path().join("writer-scratch");
    let read_scratch = root.path().join("reader-scratch");
    fs::create_dir(&scratch)?;
    fs::create_dir(&read_scratch)?;
    let journal = root.path().join("writer.sqlite");
    let cold_journal = root.path().join("reader.sqlite");
    let mut writer = ArchiveWorker::open(&journal, &scratch, id.clone())?;
    let reader = ArchiveWorker::open(&cold_journal, &read_scratch, id)?;
    let series = series();
    let cancelled = AtomicBool::new(false);
    let mut initial_peaks = [0; 5];
    let mut segment_bytes = None;
    println!(
        "heap gates: peak <= {HEAP_LIMIT}B, checkpoint growth <= {HEAP_GROWTH}B, \
         |retained| <= {RETAINED_LIMIT}B (excluding seals still owned by caller)"
    );
    println!(
        "Rust requested heap only (worker/codec/wire, disk port, fixture); excludes SQLite C \
         heap, allocator overhead, stack incl. {BUFFER_BYTES}B copy buffer, OS cache and RSS. \
         One worker at a time; no LIVE/network timing. File bytes are logical sizes."
    );
    println!(
        "catalog limits: {MAX_MANIFEST_PAGES} pages, {MAX_PAGE_ENTRIES} entries per page, \
         {MAX_DOCUMENT_BYTES}B per root/page document; restore selects at most \
         {MAX_BATCH_SEGMENTS} segments."
    );

    let run = Instant::now();
    let run_base = Counts::read();
    for generation in 1..=end {
        let checkpoint = VOLUMES.contains(&generation);
        let base = Counts::read();
        let (segments, sealing) = measured(|| {
            ((generation - 1) * GROUP..generation * GROUP)
                .map(|segment| {
                    let range = Window {
                        from_ms: start(segment),
                        to_ms: start(segment + 1),
                    };
                    let meta = SegmentMeta {
                        series: series.clone(),
                        range,
                        records: ROWS,
                        finalised: true,
                        gaps: Vec::new(),
                        revision: 0,
                        supersedes: None,
                    };
                    let mut source = Source {
                        next: range.from_ms,
                        end: range.to_ms,
                    };
                    seal(&scratch, &Allow, &meta, &mut source, budget(&cancelled))
                })
                .collect::<Result<Vec<_>>>()
        });
        let segments = segments?;
        for segment in &segments {
            let size = segment.object().encoded_bytes;
            assert_eq!(*segment_bytes.get_or_insert(size), size);
            assert!(size > BUFFER_BYTES as u64);
        }
        let prior_index_reads = store.index.gets;
        let (job, prepare) =
            measured(|| writer.prepare(&mut store, &Allow, segments, budget(&cancelled)));
        let job = job?;
        assert_eq!(job.generation, generation);
        assert_eq!(store.index.gets - prior_index_reads, generation - 1);
        let mut quota = None;
        if checkpoint {
            let pending = writer.status()?;
            assert_eq!(pending.pending_job, Some(job));
            assert!(pending.pending_bytes > GROUP * segment_bytes.unwrap());
            store.quota = store.bytes();
            let (rejected, sample) =
                measured(|| writer.publish(&mut store, &Allow, budget(&cancelled)));
            assert_eq!(rejected, Err(Error::Quota));
            assert_eq!(writer.status()?, pending);
            assert_eq!(store.bytes(), store.quota);
            assert_eq!(store.latest, generation - 1);
            assert!(sample.retained.abs() <= RETAINED_LIMIT, "{sample}");
            quota = Some((sample, pending.pending_bytes));
            store.quota = u64::MAX;
        }
        let old_bytes = store.bytes();
        let (published, publish) =
            measured(|| writer.publish(&mut store, &Allow, budget(&cancelled)));
        assert_eq!(published?, Some(job));
        assert_eq!(store.segment.files, generation * GROUP);
        assert_eq!(store.index.files, generation);
        assert_eq!(store.manifest.files, generation);
        let net = base.since().retained_delta;
        assert!(net.abs() <= RETAINED_LIMIT, "writer group net {net}B");
        assert!(empty(&scratch));
        if let Some((quota, pending_bytes)) = quota {
            assert_eq!(store.bytes() - old_bytes, pending_bytes);
            let status = writer.status()?;
            assert_eq!(status.verified_local_ack, Some(job));
            assert_eq!(status.pending_job, None);
            assert_eq!(status.pending_bytes, 0);
            let root_bytes = store.size(
                ObjectKey::Manifest {
                    generation,
                    hash: job.hash,
                },
                budget(&cancelled),
            )?;
            assert!(root_bytes <= MAX_DOCUMENT_BYTES);
            println!(
                "{generation}x pages={generation} entries={} rows={} segment={}B \
                 files: segments={}B indexes={}B manifests={}B latest_root={}B \
                 journal={}B cold_journal={}B pending_before_publish={}B",
                generation * GROUP,
                generation * GROUP * u64::from(ROWS),
                segment_bytes.unwrap(),
                store.segment.bytes,
                store.index.bytes,
                store.manifest.bytes,
                root_bytes,
                fs::metadata(&journal)?.len(),
                fs::metadata(&cold_journal)?.len(),
                pending_bytes
            );
            println!("  seal group: {sealing}; prepare: {prepare}; publish: {publish}");
            println!("  quota refusal: {quota}; writer group net={net:+}B");
            let restored =
                restore_profile(&reader, &mut store, &series, &read_scratch, job, &cancelled)?;
            let peaks = [
                sealing.peak,
                prepare.peak,
                publish.peak,
                quota.peak,
                restored,
            ];
            if generation == VOLUMES[0] {
                initial_peaks = peaks;
            }
            for (phase, (peak, initial)) in ["seal", "prepare", "publish", "quota", "restore"]
                .into_iter()
                .zip(peaks.into_iter().zip(initial_peaks))
            {
                assert!(
                    peak <= initial + HEAP_GROWTH,
                    "{generation}x {phase} peak {peak}B, 1x {initial}B"
                );
            }
        }
        let cumulative = run_base.since().retained_delta;
        assert!(
            cumulative.abs() <= RETAINED_LIMIT,
            "cumulative net {cumulative}B"
        );
        if checkpoint {
            println!("  cumulative workload net={cumulative:+}B");
        }
    }
    println!("profile elapsed {:.3}s", run.elapsed().as_secs_f64());
    Ok(())
}
