use crate::codec::{self, sql_write, SealedSegment};
use crate::wire::{self, Manifest, Page, PageRef};
use rusqlite::{blob::ZeroBlob, params, Connection, OptionalExtension};
use sha2::{Digest as _, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;
use terminal_application::archive::{
    require_export, ArchiveId, ArchiveStore, Budget, Digest, Error, ExportPolicy, HistoryImport,
    HistoryRow, ObjectKey, ObjectRef, Put, Result, SegmentMeta, SeriesIdentity, Window,
    MAX_BATCH_SEGMENTS, MAX_DOCUMENT_BYTES, MAX_MANIFEST_PAGES,
};

mod retention;
pub use retention::LocalHistory;

const DISCOVERY_PAGE: u32 = 16;
const MAX_PENDING: u64 = 240 * 1024 * 1024;
const PAGE_CACHE_ENTRIES: usize = 4;
const JOURNAL_ID: i32 = 0x5441_4a31; // TAJ1

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Published {
    pub generation: u64,
    pub hash: Digest,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SyncStatus {
    pub verified_local_ack: Option<Published>,
    pub pending_bytes: u64,
    pub pending_job: Option<Published>,
}

/// One local queue slot per account/dataset. A process/runtime owner must enforce one writer
/// across devices; this is not a distributed lease. The journal lives outside the runtime DB.
pub struct ArchiveWorker {
    journal: Connection,
    id: ArchiveId,
    scratch: PathBuf,
}

impl ArchiveWorker {
    pub fn open(journal: &Path, scratch: &Path, id: ArchiveId) -> Result<Self> {
        let db = Connection::open(journal).map_err(sql_write)?;
        let app: i32 = db
            .pragma_query_value(None, "application_id", |r| r.get(0))
            .map_err(sql_write)?;
        if app != 0 && app != JOURNAL_ID {
            return Err(Error::Integrity);
        }
        if app == 0 {
            let empty: bool = db
                .query_row("SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema)", [], |r| {
                    r.get(0)
                })
                .map_err(sql_write)?;
            if !empty {
                return Err(Error::Integrity);
            }
            db.execute_batch(
                "PRAGMA page_size=4096; PRAGMA journal_mode=DELETE; PRAGMA synchronous=FULL;",
            )
            .map_err(sql_write)?;
            db.execute_batch(&format!(
                "BEGIN IMMEDIATE;
                CREATE TABLE binding(slot INTEGER PRIMARY KEY CHECK(slot=1), account TEXT, dataset TEXT, ack BLOB) STRICT;
                CREATE TABLE pending(slot INTEGER PRIMARY KEY CHECK(slot=1), manifest BLOB NOT NULL, page BLOB NOT NULL) STRICT;
                CREATE TABLE segment(id INTEGER PRIMARY KEY, sha TEXT UNIQUE NOT NULL, body BLOB NOT NULL) STRICT;
                PRAGMA application_id={JOURNAL_ID}; PRAGMA user_version=1; COMMIT;"
            )).map_err(sql_write)?;
        }
        let version: u32 = db
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .map_err(sql_write)?;
        let page_size: u32 = db
            .pragma_query_value(None, "page_size", |r| r.get(0))
            .map_err(sql_write)?;
        if version != 1 || page_size != 4096 {
            return Err(Error::Integrity);
        }
        db.execute_batch(
            "PRAGMA journal_mode=DELETE; PRAGMA synchronous=FULL; PRAGMA temp_store=MEMORY;
            PRAGMA cache_size=-512; PRAGMA max_page_count=65536;",
        )
        .map_err(sql_write)?;
        db.execute(
            "INSERT INTO binding(slot,account,dataset) VALUES (1,?1,?2) ON CONFLICT(slot) DO NOTHING",
            params![id.account.as_str(), id.dataset.as_str()],
        ).map_err(sql_write)?;
        let bound: (String, String) = db
            .query_row(
                "SELECT account,dataset FROM binding WHERE slot=1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(sql_write)?;
        if (bound.0.as_str(), bound.1.as_str()) != (id.account.as_str(), id.dataset.as_str()) {
            return Err(Error::WrongAccount);
        }
        Ok(Self {
            journal: db,
            id,
            scratch: scratch.to_owned(),
        })
    }

    fn check_store(&self, store: &impl ArchiveStore) -> Result<()> {
        if store.identity() == &self.id {
            Ok(())
        } else {
            Err(Error::WrongAccount)
        }
    }

    fn ack(&self) -> Result<Option<Vec<u8>>> {
        self.journal
            .query_row("SELECT ack FROM binding WHERE slot=1", [], |r| r.get(0))
            .map_err(sql_write)
    }

    fn pending(&self) -> Result<Option<(Vec<u8>, Vec<u8>)>> {
        self.journal
            .query_row("SELECT manifest,page FROM pending WHERE slot=1", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()
            .map_err(sql_write)
    }

    fn published(&self, bytes: &[u8]) -> Result<Published> {
        let manifest: Manifest = wire::decode(bytes)?;
        manifest.check(&self.id, manifest.generation)?;
        Ok(Published {
            generation: manifest.generation,
            hash: wire::hash(bytes),
        })
    }

    pub fn status(&self) -> Result<SyncStatus> {
        let pending_bytes = self
            .journal
            .query_row(
                "SELECT coalesce((SELECT sum(length(body)) FROM segment),0) +
             coalesce((SELECT length(page)+length(manifest) FROM pending),0)",
                [],
                |r| r.get(0),
            )
            .map_err(sql_write)?;
        let pending_job = self
            .pending()?
            .map(|(bytes, _)| self.published(&bytes))
            .transpose()?;
        let verified_local_ack = self
            .ack()?
            .as_deref()
            .map(|bytes| self.published(bytes))
            .transpose()?;
        Ok(SyncStatus {
            verified_local_ack,
            pending_bytes,
            pending_job,
        })
    }

    /// Resolve latest remote generation before enqueueing. Stable job ID is its manifest hash.
    /// All seals and policy checks must succeed before the one durable queue transaction.
    pub fn prepare(
        &mut self,
        store: &mut impl ArchiveStore,
        policy: &impl ExportPolicy,
        segments: Vec<SealedSegment>,
        budget: Budget<'_>,
    ) -> Result<Published> {
        budget.check()?;
        self.check_store(store)?;
        if self.pending()?.is_some() {
            return Err(Error::Busy);
        }
        if !(1..=MAX_BATCH_SEGMENTS).contains(&segments.len()) {
            return Err(Error::Limit);
        }
        let mut segments = segments;
        segments.sort_by_key(|s| s.object().hash);
        let page = Page::new(segments.iter().map(|s| s.entry.clone()).collect());
        let checked = page.checked()?;
        let mut total: u64 = 0;
        for (object, meta) in &checked {
            require_export(policy, &meta.series)?;
            total += object.encoded_bytes;
        }
        for (i, (_, meta)) in checked.iter().enumerate() {
            if checked[..i]
                .iter()
                .any(|(_, previous)| overlaps_original(previous, meta))
            {
                return Err(Error::Integrity);
            }
        }
        if total > MAX_PENDING {
            return Err(Error::Limit);
        }
        let mut cache = PageCache::default();
        let latest = self.discover(store, None, false, &mut cache, budget)?;
        let (generation, mut pages) = if let Some((latest, _)) = latest {
            check_revisions(store, &latest, &checked, &mut cache, budget)?;
            (
                latest.generation.checked_add(1).ok_or(Error::Limit)?,
                latest.pages,
            )
        } else {
            if checked.iter().any(|(_, meta)| meta.supersedes.is_some()) {
                return Err(Error::Integrity);
            }
            (1, Vec::new())
        };
        if pages.len() >= MAX_MANIFEST_PAGES {
            return Err(Error::Limit);
        }
        let page_bytes = wire::encode(&page)?;
        pages.push(PageRef::new(&page, &page_bytes)?);
        let manifest = Manifest::new(&self.id, generation, pages);
        manifest.check(&self.id, generation)?;
        let manifest_bytes = wire::encode(&manifest)?;
        if total + (page_bytes.len() + manifest_bytes.len()) as u64 > MAX_PENDING {
            return Err(Error::Limit);
        }
        let job = self.published(&manifest_bytes)?;
        let tx = self
            .journal
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(sql_write)?;
        tx.execute(
            "INSERT INTO pending VALUES (1,?1,?2)",
            params![manifest_bytes, page_bytes],
        )
        .map_err(sql_write)?;
        for segment in segments {
            let object = segment.object();
            let row = tx
                .execute(
                    "INSERT INTO segment(sha,body) VALUES (?1,?2)",
                    params![
                        wire::hex(object.hash),
                        ZeroBlob(object.encoded_bytes as i32)
                    ],
                )
                .map(|_| tx.last_insert_rowid())
                .map_err(sql_write)?;
            let mut blob = tx
                .blob_open("main", "segment", "body", row, false)
                .map_err(sql_write)?;
            if codec::stream(
                &mut segment.reopen()?,
                &mut blob,
                object.encoded_bytes,
                budget,
            )? != object
            {
                return Err(Error::Integrity);
            }
        }
        tx.commit().map_err(sql_write)?;
        Ok(job)
    }

    /// Resume the same job, with a freshly checked export policy. A 202 or invisible object
    /// leaves the journal untouched. Retry within a caller-controlled deadline/schedule.
    pub fn publish(
        &mut self,
        store: &mut impl ArchiveStore,
        policy: &impl ExportPolicy,
        budget: Budget<'_>,
    ) -> Result<Option<Published>> {
        budget.check()?;
        self.check_store(store)?;
        let Some((bytes, page_bytes)) = self.pending()? else {
            return Ok(None);
        };
        let job = self.published(&bytes)?;
        let manifest: Manifest = wire::decode(&bytes)?;
        let page: Page = wire::decode(&page_bytes)?;
        let entries = page.checked()?;
        let page_ref = PageRef::new(&page, &page_bytes)?;
        if manifest.pages.last() != Some(&page_ref) {
            return Err(Error::Integrity);
        }
        for (_, meta) in &entries {
            require_export(policy, &meta.series)?;
        }
        check_pending_generation(store, job, budget)?;
        for (object, _) in entries {
            let row: i64 = self
                .journal
                .query_row(
                    "SELECT id FROM segment WHERE sha=?1",
                    [wire::hex(object.hash)],
                    |r| r.get(0),
                )
                .map_err(sql_write)?;
            let mut blob = self
                .journal
                .blob_open("main", "segment", "body", row, true)
                .map_err(sql_write)?;
            if blob.len() as u64 != object.encoded_bytes {
                return Err(Error::Integrity);
            }
            // Verify local journal data before issuing any PUT for this object.
            if codec::stream(&mut blob, &mut io::sink(), object.encoded_bytes, budget)? != object {
                return Err(Error::Integrity);
            }
            use std::io::{Seek, SeekFrom};
            blob.seek(SeekFrom::Start(0)).map_err(|_| Error::LocalIo)?;
            put_verified(
                store,
                ObjectKey::Segment(object.hash),
                object,
                &mut blob,
                budget,
            )?;
        }
        let object = page_ref.object.object(MAX_DOCUMENT_BYTES)?;
        put_verified(
            store,
            ObjectKey::Index(object.hash),
            object,
            &mut page_bytes.as_slice(),
            budget,
        )?;
        let object = ObjectRef {
            hash: job.hash,
            encoded_bytes: bytes.len() as u64,
        };
        put_verified(
            store,
            ObjectKey::Manifest {
                generation: job.generation,
                hash: job.hash,
            },
            object,
            &mut bytes.as_slice(),
            budget,
        )?;
        budget.check()?;
        let tx = self.journal.transaction().map_err(sql_write)?;
        tx.execute("UPDATE binding SET ack=?1 WHERE slot=1", [bytes])
            .map_err(sql_write)?;
        tx.execute_batch("DELETE FROM pending; DELETE FROM segment;")
            .map_err(sql_write)?;
        tx.commit().map_err(sql_write)?;
        Ok(Some(job))
    }

    /// Cold restore only exact series/window. Discovery may fall back on missing objects,
    /// but malformed data is an integrity error, not permission to hide it.
    pub fn restore(
        &self,
        store: &mut impl ArchiveStore,
        series: &SeriesIdentity,
        window: Window,
        sink: &mut impl HistoryImport,
        budget: Budget<'_>,
    ) -> Result<Option<Published>> {
        window.validate()?;
        sink.check_archive(&self.id)?;
        let mut cache = PageCache::default();
        let Some((manifest, bytes)) =
            self.discover(store, Some((series, window)), true, &mut cache, budget)?
        else {
            return Ok(None);
        };
        let entries = select(store, &manifest, series, window, &mut cache, budget)?;
        if entries.is_empty() {
            return Err(Error::Missing);
        }
        let mut verified = Vec::new();
        for (object, meta) in entries {
            let mut file = NamedTempFile::new_in(&self.scratch).map_err(|_| Error::LocalIo)?;
            read_verified(
                store,
                ObjectKey::Segment(object.hash),
                object,
                &mut file,
                budget,
            )?;
            codec::decode(file.path(), &meta, budget)?;
            verified.push((object, meta, file));
        }
        // All required files verified before the first transaction. Each sink call must be
        // transactional and idempotent; a cancelled multi-segment import can resume safely.
        for (object, meta, file) in verified {
            let rows = codec::decode(file.path(), &meta, budget)?;
            let from = rows.partition_point(|row| row.event_ms < window.from_ms);
            let to = rows.partition_point(|row| row.event_ms < window.to_ms);
            budget.check()?;
            sink.import_verified(object, &meta, window, &rows[from..to])?;
        }
        Ok(Some(self.published(&bytes)?))
    }

    /// Perform the mandatory remote read-back; the local retention transaction must still
    /// check pins and current policy atomically. This function never deletes anything.
    pub fn verify_restorable(
        &self,
        store: &mut impl ArchiveStore,
        object: ObjectRef,
        meta: &SegmentMeta,
        budget: Budget<'_>,
    ) -> Result<()> {
        self.verified_restorable_rows(store, object, meta, budget)
            .map(drop)
    }

    // The same proof as verify_restorable, retaining the decoded rows for local comparison.
    fn verified_restorable_rows(
        &self,
        store: &mut impl ArchiveStore,
        object: ObjectRef,
        meta: &SegmentMeta,
        budget: Budget<'_>,
    ) -> Result<Vec<HistoryRow>> {
        let mut cache = PageCache::default();
        let Some((manifest, catalog)) = self.discover(
            store,
            Some((&meta.series, meta.range)),
            false,
            &mut cache,
            budget,
        )?
        else {
            return Err(Error::Missing);
        };
        if !select(
            store,
            &manifest,
            &meta.series,
            meta.range,
            &mut cache,
            budget,
        )?
        .contains(&(object, meta.clone()))
        {
            return Err(Error::Missing);
        }
        let mut file = NamedTempFile::new_in(&self.scratch).map_err(|_| Error::LocalIo)?;
        read_verified(
            store,
            ObjectKey::Segment(object.hash),
            object,
            &mut file,
            budget,
        )?;
        let rows = codec::decode(file.path(), meta, budget)?;
        // Reobserve the exact catalogue and its required object sizes after the read-back.
        // A changed generation or a removal observed before the proof returns invalidates it.
        // A fresh cache is essential: this is an independent remote reobservation.
        let Some((_, current)) = self.discover(
            store,
            Some((&meta.series, meta.range)),
            false,
            &mut PageCache::default(),
            budget,
        )?
        else {
            return Err(Error::Missing);
        };
        if current != catalog {
            return Err(Error::Verifying);
        }
        budget.check()?;
        Ok(rows)
    }

    fn discover(
        &self,
        store: &mut impl ArchiveStore,
        requested: Option<(&SeriesIdentity, Window)>,
        allow_fallback: bool,
        cache: &mut PageCache,
        budget: Budget<'_>,
    ) -> Result<Option<(Manifest, Vec<u8>)>> {
        self.check_store(store)?;
        let ack = self.status()?.verified_local_ack;
        let mut last = None;
        let mut missing = false;
        // One look-ahead item catches same-generation names at the end of the bounded page.
        let mut keys = Vec::new();
        budget.check()?;
        let listing = store.manifests(0, DISCOVERY_PAGE + 1, budget)?;
        if listing.len() > DISCOVERY_PAGE as usize + 1 {
            return Err(Error::Limit);
        }
        for key in listing {
            let ObjectKey::Manifest { generation, hash } = key else {
                return Err(Error::InvalidProtocol);
            };
            if generation == 0 || last.is_some_and(|previous| generation >= previous) {
                return Err(Error::Integrity);
            }
            last = Some(generation);
            keys.push((key, generation, hash));
        }
        for (key, generation, hash) in keys.into_iter().take(if allow_fallback {
            DISCOVERY_PAGE as usize
        } else {
            1
        }) {
            if !allow_fallback && ack.is_some_and(|ack| generation < ack.generation) {
                return Err(Error::Integrity);
            }
            if ack.is_some_and(|ack| generation == ack.generation && hash != ack.hash) {
                return Err(Error::Integrity);
            }
            let mut bytes = Vec::new();
            let outcome = (|| {
                let object = ObjectRef {
                    hash,
                    encoded_bytes: store.size(key, budget)?,
                };
                if !(1..=MAX_DOCUMENT_BYTES).contains(&object.encoded_bytes) {
                    return Err(Error::Limit);
                }
                read_verified(store, key, object, &mut bytes, budget)?;
                let manifest: Manifest = wire::decode(&bytes)?;
                manifest.check(&self.id, generation)?;
                if let Some((series, window)) = requested {
                    for (object, _) in select(store, &manifest, series, window, cache, budget)? {
                        if store.size(ObjectKey::Segment(object.hash), budget)?
                            != object.encoded_bytes
                        {
                            return Err(Error::Integrity);
                        }
                    }
                }
                Ok(manifest)
            })();
            match outcome {
                Ok(manifest) => return Ok(Some((manifest, bytes))),
                Err(Error::Missing) if allow_fallback => missing = true,
                Err(Error::Missing) => return Err(Error::Verifying),
                Err(error) => return Err(error),
            }
        }
        if missing || ack.is_some() {
            Err(Error::Missing)
        } else {
            Ok(None)
        }
    }
}

fn check_pending_generation(
    store: &mut impl ArchiveStore,
    job: Published,
    budget: Budget<'_>,
) -> Result<()> {
    let listing = store.manifests(0, 2, budget)?;
    if listing.len() > 2 {
        return Err(Error::Limit);
    }
    let mut keys = listing.into_iter().map(|key| match key {
        ObjectKey::Manifest { generation, hash } if generation > 0 => Ok((generation, hash)),
        _ => Err(Error::Integrity),
    });
    match keys.next().transpose()? {
        Some((generation, hash)) => {
            if keys
                .next()
                .transpose()?
                .is_some_and(|(next, _)| next >= generation)
                || generation > job.generation
                || (generation == job.generation && hash != job.hash)
            {
                return Err(Error::Integrity);
            }
            if generation < job.generation - 1 {
                return Err(Error::Verifying);
            }
        }
        None if job.generation != 1 => return Err(Error::Verifying),
        None => {}
    }
    Ok(())
}

// Per-operation cache of verified canonical bytes; never retain remote availability across calls.
// Four individually limited documents bound stored payload to 4 * MAX_DOCUMENT_BYTES.
#[derive(Default)]
struct PageCache(VecDeque<(Digest, Vec<u8>)>);

fn fetch_page(
    store: &mut impl ArchiveStore,
    reference: &PageRef,
    cache: &mut PageCache,
    budget: Budget<'_>,
) -> Result<Page> {
    let object = reference.object.object(MAX_DOCUMENT_BYTES)?;
    budget.check()?;
    let bytes = if let Some(position) = cache.0.iter().position(|(hash, _)| *hash == object.hash) {
        let item = cache.0.remove(position).ok_or(Error::Integrity)?;
        cache.0.push_back(item);
        &cache.0.back().ok_or(Error::Integrity)?.1
    } else {
        let mut bytes = Vec::new();
        read_verified(
            store,
            ObjectKey::Index(object.hash),
            object,
            &mut bytes,
            budget,
        )?;
        if cache.0.len() == PAGE_CACHE_ENTRIES {
            cache.0.pop_front();
        }
        cache.0.push_back((object.hash, bytes));
        &cache.0.back().ok_or(Error::Integrity)?.1
    };
    let page = wire::decode(bytes)?;
    if PageRef::new(&page, bytes)? != *reference {
        return Err(Error::Integrity);
    }
    Ok(page)
}

fn select(
    store: &mut impl ArchiveStore,
    manifest: &Manifest,
    series: &SeriesIdentity,
    window: Window,
    cache: &mut PageCache,
    budget: Budget<'_>,
) -> Result<Vec<(ObjectRef, SegmentMeta)>> {
    let mut selected = Vec::new();
    let mut seen = HashSet::new();
    for reference in &manifest.pages {
        if !Window::try_from(reference.range)?.overlaps(window) {
            continue;
        }
        for (object, meta) in fetch_page(store, reference, cache, budget)?.checked()? {
            if &meta.series == series && meta.range.overlaps(window) {
                if selected.len() >= MAX_BATCH_SEGMENTS {
                    return Err(Error::Limit);
                }
                if !seen.insert(object.hash) {
                    return Err(Error::Integrity);
                }
                selected.push((object, meta));
            }
        }
    }
    let positions: HashMap<_, _> = selected
        .iter()
        .map(|(object, meta)| (object.hash, meta))
        .collect();
    let mut superseded = HashSet::new();
    for (i, (_, meta)) in selected.iter().enumerate() {
        if selected[..i]
            .iter()
            .any(|(_, other)| overlaps_original(other, meta))
        {
            return Err(Error::Integrity);
        }
        if let Some(previous) = meta.supersedes {
            if !superseded.insert(previous) {
                return Err(Error::Integrity);
            }
            let previous = positions.get(&previous).ok_or(Error::Integrity)?;
            if meta.range != previous.range
                || previous.revision.checked_add(1) != Some(meta.revision)
            {
                return Err(Error::Integrity);
            }
        }
    }
    selected.sort_by_key(|(object, meta)| (meta.range.from_ms, meta.revision, object.hash));
    Ok(selected)
}

fn overlaps_original(left: &SegmentMeta, right: &SegmentMeta) -> bool {
    left.revision == 0
        && right.revision == 0
        && left.series == right.series
        && left.range.overlaps(right.range)
}

fn check_revisions(
    store: &mut impl ArchiveStore,
    latest: &Manifest,
    incoming: &[(ObjectRef, SegmentMeta)],
    cache: &mut PageCache,
    budget: Budget<'_>,
) -> Result<()> {
    let mut predecessors = HashSet::new();
    for page in &latest.pages {
        for (old_object, old) in fetch_page(store, page, cache, budget)?.checked()? {
            for (object, new) in incoming {
                if object.hash == old_object.hash
                    || overlaps_original(&old, new)
                    || old
                        .supersedes
                        .is_some_and(|hash| Some(hash) == new.supersedes)
                {
                    return Err(Error::Integrity);
                }
                if new.supersedes == Some(old_object.hash) {
                    if new.series != old.series
                        || new.range != old.range
                        || old.revision.checked_add(1) != Some(new.revision)
                    {
                        return Err(Error::Integrity);
                    }
                    predecessors.insert(old_object.hash);
                }
            }
        }
    }
    for (_, new) in incoming {
        if let Some(hash) = new.supersedes {
            if !predecessors.remove(&hash) {
                return Err(Error::Integrity);
            }
        }
    }
    Ok(())
}

fn put_verified(
    store: &mut impl ArchiveStore,
    key: ObjectKey,
    object: ObjectRef,
    input: &mut dyn Read,
    budget: Budget<'_>,
) -> Result<()> {
    match read_verified(store, key, object, &mut io::sink(), budget) {
        Ok(()) => return Ok(()),
        Err(Error::Missing) => {}
        Err(error) => return Err(error),
    }
    match store.put(key, object.encoded_bytes, input, budget)? {
        Put::Pending => Err(Error::Verifying),
        Put::Created | Put::AlreadyExists => {
            read_verified(store, key, object, &mut io::sink(), budget).map_err(|error| {
                if error == Error::Missing {
                    Error::Verifying
                } else {
                    error
                }
            })
        }
    }
}

fn read_verified(
    store: &mut impl ArchiveStore,
    key: ObjectKey,
    object: ObjectRef,
    output: &mut dyn Write,
    budget: Budget<'_>,
) -> Result<()> {
    struct Checked<'a> {
        sha: Sha256,
        output: &'a mut dyn Write,
        size: u64,
        limit: u64,
        exceeded: bool,
    }

    impl Write for Checked<'_> {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            if data.len() as u64 > self.limit.saturating_sub(self.size) {
                self.exceeded = true;
                return Err(io::Error::other("archive object exceeds expected size"));
            }
            self.output.write_all(data)?;
            self.sha.update(data);
            self.size += data.len() as u64;
            Ok(data.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            self.output.flush()
        }
    }

    budget.check()?;
    let mut checked = Checked {
        sha: Sha256::new(),
        output,
        size: 0,
        limit: object.encoded_bytes,
        exceeded: false,
    };
    let measured = store.get(key, object.encoded_bytes, &mut checked, budget);
    if checked.exceeded || measured == Err(Error::Limit) {
        return Err(Error::Integrity);
    }
    if measured? != checked.size
        || checked.size != object.encoded_bytes
        || Digest(checked.sha.finalize().into()) != object.hash
    {
        return Err(Error::Integrity);
    }
    budget.check()
}
