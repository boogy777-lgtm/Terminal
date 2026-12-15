use super::ArchiveWorker;
use crate::codec::sql_write;
use crate::wire::{self, Entry, Meta, Reference};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use std::path::Path;
use terminal_application::archive::{
    ArchiveId, ArchiveStore, Budget, CalculationInput, Component, Digest, Error, EvictionOutcome,
    HistoryImport, HistoryRow, ObjectRef, RawReplay, Result, RetentionPolicy, SegmentMeta, Window,
    MAX_BATCH_SEGMENTS,
};

const HISTORY_ID: i32 = 0x5441_4831; // TAH1
const MAX_PAGES: u32 = 65_536; // 256 MiB at 4 KiB per page

/// Private, actor-owned SQLite cache for verified historical rows only. One owner uses the
/// handle; it is not the archive worker's publication journal or the live history database.
pub struct LocalHistory {
    db: Connection,
    archive: ArchiveId,
}

impl LocalHistory {
    pub fn open(path: &Path, archive: ArchiveId) -> Result<Self> {
        let mut db = Connection::open(path).map_err(sql_write)?;
        db.execute_batch(
            "PRAGMA foreign_keys=ON; PRAGMA trusted_schema=OFF; PRAGMA synchronous=FULL;
             PRAGMA temp_store=MEMORY; PRAGMA cache_size=-512;",
        )
        .map_err(sql_write)?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_write)?;
        let app: i32 = tx
            .pragma_query_value(None, "application_id", |r| r.get(0))
            .map_err(sql_write)?;
        if app == 0 {
            let empty: bool = tx
                .query_row("SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema)", [], |r| {
                    r.get(0)
                })
                .map_err(sql_write)?;
            if !empty {
                return Err(Error::Integrity);
            }
            tx.execute_batch(
                "CREATE TABLE binding(slot INTEGER PRIMARY KEY CHECK(slot=1),
                     account TEXT NOT NULL, dataset TEXT NOT NULL) STRICT;
                 CREATE TABLE segment(hash BLOB PRIMARY KEY CHECK(length(hash)=32),
                     descriptor BLOB NOT NULL) STRICT, WITHOUT ROWID;
                 CREATE TABLE coverage(hash BLOB NOT NULL REFERENCES segment(hash),
                     from_ms INTEGER NOT NULL, to_ms INTEGER NOT NULL CHECK(from_ms<to_ms),
                     PRIMARY KEY(hash,from_ms)) STRICT, WITHOUT ROWID;
                 CREATE TABLE history(hash BLOB NOT NULL REFERENCES segment(hash),
                     event_ms INTEGER NOT NULL, received_ms INTEGER NOT NULL, available_ms INTEGER,
                     scaled_value INTEGER NOT NULL, PRIMARY KEY(hash,event_ms)) STRICT, WITHOUT ROWID;
                 CREATE TABLE pin(study TEXT NOT NULL, hash BLOB NOT NULL REFERENCES segment(hash),
                     PRIMARY KEY(study,hash)) STRICT, WITHOUT ROWID;
                 CREATE INDEX pin_segment ON pin(hash);",
            )
            .map_err(sql_write)?;
            tx.execute(
                "INSERT INTO binding VALUES (1,?1,?2)",
                params![archive.account.as_str(), archive.dataset.as_str()],
            )
            .map_err(sql_write)?;
            tx.pragma_update(None, "application_id", HISTORY_ID)
                .map_err(sql_write)?;
            tx.pragma_update(None, "user_version", 1)
                .map_err(sql_write)?;
        } else if app != HISTORY_ID {
            return Err(Error::Integrity);
        }
        let version: u32 = tx
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .map_err(sql_write)?;
        let page_size: u32 = tx
            .pragma_query_value(None, "page_size", |r| r.get(0))
            .map_err(sql_write)?;
        if version != 1 || page_size != 4096 {
            return Err(Error::Integrity);
        }
        check_binding(&tx, &archive)?;
        tx.commit().map_err(sql_write)?;
        let page_limit: u32 = db
            .query_row(&format!("PRAGMA max_page_count={MAX_PAGES}"), [], |r| {
                r.get(0)
            })
            .map_err(sql_write)?;
        if page_limit != MAX_PAGES {
            return Err(Error::Limit);
        }
        Ok(Self { db, archive })
    }

    pub fn replay(&mut self, input: &CalculationInput) -> Result<RawReplay> {
        self.check_archive(&input.archive)?;
        let tx = self.db.transaction().map_err(sql_write)?;
        if !has_exact_coverage(&tx, input)? {
            return Ok(RawReplay::MissingRaw);
        }
        let rows = read_rows(&tx, input.object.hash, input.window, input.segment.records)?;
        Ok(RawReplay::Exact(rows))
    }

    /// Add all the calculation's exact inputs to a research hold, or none. Each hold protects
    /// the entire segment, even when the calculation references only a subwindow.
    pub fn pin(&mut self, study: &Component, inputs: &[CalculationInput]) -> Result<()> {
        if inputs.is_empty() || inputs.len() > MAX_BATCH_SEGMENTS {
            return Err(Error::Limit);
        }
        for input in inputs {
            self.check_archive(&input.archive)?;
        }
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_write)?;
        for input in inputs {
            if !has_exact_coverage(&tx, input)? {
                return Err(Error::Missing);
            }
            tx.execute(
                "INSERT INTO pin VALUES (?1,?2) ON CONFLICT DO NOTHING",
                params![study.as_str(), &input.object.hash.0],
            )
            .map_err(sql_write)?;
        }
        tx.commit().map_err(sql_write)
    }

    /// Release only this research hold, not other studies' holds or any history.
    pub fn unpin(&mut self, study: &Component) -> Result<()> {
        self.db
            .execute("DELETE FROM pin WHERE study=?1", [study.as_str()])
            .map_err(sql_write)?;
        Ok(())
    }

    /// Attempt exactly one whole-segment eviction. Nothing is written until the remote
    /// proof has returned; no remote operation is made inside the write transaction.
    pub fn evict(
        &mut self,
        worker: &ArchiveWorker,
        store: &mut impl ArchiveStore,
        object: ObjectRef,
        policy: &RetentionPolicy,
        now_ms: i64,
        budget: Budget<'_>,
    ) -> Result<EvictionOutcome> {
        self.check_archive(&worker.id)?;
        worker.check_store(store)?;
        budget.check()?;
        let version = data_version(&self.db)?;
        let Some(descriptor) = stored_entry(&self.db, object.hash)? else {
            return Ok(EvictionOutcome::NotRetained);
        };
        let (stored, meta) = wire::decode::<Entry>(&descriptor)?.checked()?;
        if stored != object {
            return Err(Error::Integrity);
        }
        if !policy.permits_eviction(&meta, now_ms) {
            return Ok(EvictionOutcome::Kept);
        }
        if is_pinned(&self.db, object.hash)? {
            return Ok(EvictionOutcome::Pinned);
        }
        let verified = worker.verified_restorable_rows(store, object, &meta, budget)?;
        budget.check()?;

        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_write)?;
        budget.check()?;
        check_binding(&tx, &self.archive)?;
        match stored_entry(&tx, object.hash)? {
            None => return Ok(EvictionOutcome::NotRetained),
            Some(current) if current != descriptor => return Err(Error::Integrity),
            Some(_) => {}
        }
        if is_pinned(&tx, object.hash)? {
            return Ok(EvictionOutcome::Pinned);
        }
        // Normal calls are serialized by the actor. Also refuse stale proof on a commit from
        // any other connection while the actor was outside its write transaction.
        if data_version(&tx)? != version {
            return Err(Error::Busy);
        }
        let outside: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM history WHERE hash=?1 AND (event_ms<?2 OR event_ms>=?3))
                     OR EXISTS(SELECT 1 FROM coverage WHERE hash=?1 AND (from_ms<?2 OR to_ms>?3))",
                params![&object.hash.0, meta.range.from_ms, meta.range.to_ms],
                |r| r.get(0),
            )
            .map_err(sql_write)?;
        if outside {
            return Err(Error::Integrity);
        }
        compare_covered_rows(&tx, object.hash, meta.range, meta.records, &verified)?;
        budget.check()?;
        tx.execute("DELETE FROM history WHERE hash=?1", [&object.hash.0])
            .map_err(sql_write)?;
        tx.execute("DELETE FROM coverage WHERE hash=?1", [&object.hash.0])
            .map_err(sql_write)?;
        if tx
            .execute("DELETE FROM segment WHERE hash=?1", [&object.hash.0])
            .map_err(sql_write)?
            != 1
        {
            return Err(Error::Integrity);
        }
        budget.check()?;
        tx.commit().map_err(sql_write)?;
        Ok(EvictionOutcome::Evicted)
    }
}

impl HistoryImport for LocalHistory {
    fn check_archive(&self, archive: &ArchiveId) -> Result<()> {
        if archive != &self.archive {
            return Err(Error::WrongAccount);
        }
        Ok(())
    }

    fn import_verified(
        &mut self,
        object: ObjectRef,
        meta: &SegmentMeta,
        requested: Window,
        rows: &[HistoryRow],
    ) -> Result<()> {
        requested.validate()?;
        meta.validate()?;
        let descriptor = descriptor(object, meta)?;
        let window = requested
            .intersection(meta.range)
            .ok_or(Error::InvalidMetadata)?;
        if rows.len() > meta.records as usize
            || rows.windows(2).any(|p| p[0].event_ms >= p[1].event_ms)
            || rows.iter().any(|row| {
                let gap = meta.gaps.partition_point(|g| g.to_ms <= row.event_ms);
                !window.contains(row.event_ms)
                    || meta.gaps.get(gap).is_some_and(|g| g.contains(row.event_ms))
            })
        {
            return Err(Error::InvalidMetadata);
        }
        let hash = object.hash;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_write)?;
        match stored_entry(&tx, hash)? {
            Some(stored) if stored != descriptor => return Err(Error::Integrity),
            Some(_) => compare_covered_rows(&tx, hash, window, meta.records, rows)?,
            None => {
                tx.execute(
                    "INSERT INTO segment VALUES (?1,?2)",
                    params![&hash.0, descriptor],
                )
                .map_err(sql_write)?;
            }
        }
        {
            let mut insert = tx
                .prepare("INSERT INTO history VALUES (?1,?2,?3,?4,?5) ON CONFLICT DO NOTHING")
                .map_err(sql_write)?;
            for row in rows {
                insert
                    .execute(params![
                        &hash.0,
                        row.event_ms,
                        row.received_ms,
                        row.available_ms,
                        row.scaled_value
                    ])
                    .map_err(sql_write)?;
            }
        }
        let merged = merge_coverage(&tx, hash, window)?;
        let count: u32 = tx
            .query_row(
                "SELECT count(*) FROM history WHERE hash=?1",
                [&hash.0],
                |r| r.get(0),
            )
            .map_err(sql_write)?;
        if count > meta.records || (merged == meta.range && count != meta.records) {
            return Err(Error::Integrity);
        }
        tx.commit().map_err(sql_write)
    }
}

fn data_version(db: &Connection) -> Result<i64> {
    db.pragma_query_value(None, "data_version", |r| r.get(0))
        .map_err(sql_write)
}

fn check_binding(db: &Connection, archive: &ArchiveId) -> Result<()> {
    let bound: (String, String) = db
        .query_row(
            "SELECT account,dataset FROM binding WHERE slot=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(sql_write)?;
    if (bound.0.as_str(), bound.1.as_str()) != (archive.account.as_str(), archive.dataset.as_str())
    {
        return Err(Error::WrongAccount);
    }
    Ok(())
}

fn descriptor(object: ObjectRef, meta: &SegmentMeta) -> Result<Vec<u8>> {
    let entry = Entry {
        object: Reference::new(object),
        meta: Meta::from(meta),
    };
    entry.checked()?;
    wire::encode(&entry)
}

fn stored_entry(db: &Connection, hash: Digest) -> Result<Option<Vec<u8>>> {
    db.query_row(
        "SELECT descriptor FROM segment WHERE hash=?1",
        [&hash.0],
        |r| r.get(0),
    )
    .optional()
    .map_err(sql_write)
}

fn is_pinned(db: &Connection, hash: Digest) -> Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pin WHERE hash=?1)",
        [&hash.0],
        |r| r.get(0),
    )
    .map_err(sql_write)
}

fn has_exact_coverage(db: &Connection, input: &CalculationInput) -> Result<bool> {
    input.validate()?;
    let Some(stored) = stored_entry(db, input.object.hash)? else {
        return Ok(false);
    };
    if stored != descriptor(input.object, &input.segment)? {
        return Err(Error::Integrity);
    }
    if input.segment.gaps.iter().any(|g| g.overlaps(input.window)) {
        return Ok(false);
    }
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM coverage WHERE hash=?1 AND from_ms<=?2 AND to_ms>=?3)",
        params![
            &input.object.hash.0,
            input.window.from_ms,
            input.window.to_ms
        ],
        |r| r.get(0),
    )
    .map_err(sql_write)
}

fn read_rows(
    db: &Connection,
    hash: Digest,
    window: Window,
    records: u32,
) -> Result<Vec<HistoryRow>> {
    let mut statement = db
        .prepare_cached(
            "SELECT event_ms,received_ms,available_ms,scaled_value FROM history
         WHERE hash=?1 AND event_ms>=?2 AND event_ms<?3 ORDER BY event_ms LIMIT ?4",
        )
        .map_err(sql_write)?;
    let rows = statement
        .query_map(
            params![&hash.0, window.from_ms, window.to_ms, records + 1],
            |r| {
                Ok(HistoryRow {
                    event_ms: r.get(0)?,
                    received_ms: r.get(1)?,
                    available_ms: r.get(2)?,
                    scaled_value: r.get(3)?,
                })
            },
        )
        .map_err(sql_write)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(sql_write)?;
    if rows.len() > records as usize {
        return Err(Error::Integrity);
    }
    Ok(rows)
}

/// Compare every covered slice, including verified empty slices. An already-retained slice
/// may not gain/lose a row or change its availability or value on reimport or eviction.
fn compare_covered_rows(
    db: &Connection,
    hash: Digest,
    window: Window,
    records: u32,
    expected: &[HistoryRow],
) -> Result<()> {
    fn crop(rows: &[HistoryRow], window: Window) -> &[HistoryRow] {
        let from = rows.partition_point(|r| r.event_ms < window.from_ms);
        let to = rows.partition_point(|r| r.event_ms < window.to_ms);
        &rows[from..to]
    }

    let cached = read_rows(db, hash, window, records)?;
    let mut statement = db
        .prepare_cached(
            "SELECT max(from_ms,?2),min(to_ms,?3) FROM coverage
             WHERE hash=?1 AND from_ms<?3 AND to_ms>?2 ORDER BY from_ms",
        )
        .map_err(sql_write)?;
    let ranges = statement
        .query_map(params![&hash.0, window.from_ms, window.to_ms], |r| {
            Ok(Window {
                from_ms: r.get(0)?,
                to_ms: r.get(1)?,
            })
        })
        .map_err(sql_write)?;
    let mut accounted = 0;
    let mut previous_end = None;
    for range in ranges {
        let range = range.map_err(sql_write)?;
        if previous_end.is_some_and(|end| end >= range.from_ms) {
            return Err(Error::Integrity);
        }
        let stored = crop(&cached, range);
        if stored != crop(expected, range) {
            return Err(Error::Integrity);
        }
        accounted += stored.len();
        previous_end = Some(range.to_ms);
    }
    if accounted != cached.len() {
        return Err(Error::Integrity);
    }
    Ok(())
}

fn merge_coverage(db: &Connection, hash: Digest, window: Window) -> Result<Window> {
    let parameters = params![&hash.0, window.from_ms, window.to_ms];
    let merged = db
        .query_row(
            "SELECT min(coalesce(min(from_ms),?2),?2),max(coalesce(max(to_ms),?3),?3)
             FROM coverage WHERE hash=?1 AND from_ms<=?3 AND to_ms>=?2",
            parameters,
            |r| {
                Ok(Window {
                    from_ms: r.get(0)?,
                    to_ms: r.get(1)?,
                })
            },
        )
        .map_err(sql_write)?;
    db.execute(
        "DELETE FROM coverage WHERE hash=?1 AND from_ms<=?3 AND to_ms>=?2",
        parameters,
    )
    .map_err(sql_write)?;
    db.execute(
        "INSERT INTO coverage VALUES (?1,?2,?3)",
        params![&hash.0, merged.from_ms, merged.to_ms],
    )
    .map_err(sql_write)?;
    Ok(merged)
}
