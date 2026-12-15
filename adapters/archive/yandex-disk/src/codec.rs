use crate::wire::{self, Entry, Meta, Reference};
use rusqlite::{limits::Limit, params, Connection, OpenFlags};
use sha2::{Digest as _, Sha256};
use std::io::{self, Read, Write};
use std::path::Path;
use tempfile::NamedTempFile;
use terminal_application::archive::{
    require_export, Budget, Digest, Error, ExportPolicy, HistoryRow, HistorySnapshot, ObjectRef,
    Result, SegmentMeta, BUFFER_BYTES, MAX_DECODED_BYTES, MAX_DOCUMENT_BYTES, MAX_SEGMENT_BYTES,
};

const APPLICATION_ID: i32 = 0x5441_5231; // TAR1
const META: &str =
    "CREATE TABLE history_meta(id INTEGER PRIMARY KEY CHECK(id=1), body BLOB NOT NULL) STRICT";
const ROWS: &str = "CREATE TABLE history(event_ms INTEGER PRIMARY KEY, received_ms INTEGER NOT NULL, available_ms INTEGER, scaled_value INTEGER NOT NULL) STRICT";

pub struct SealedSegment {
    pub(crate) entry: Entry,
    file: NamedTempFile,
}

impl SealedSegment {
    pub fn object(&self) -> ObjectRef {
        // Only constructed from the verified writer below.
        self.entry
            .object
            .object(MAX_SEGMENT_BYTES)
            .expect("sealed object")
    }

    pub(crate) fn reopen(&self) -> Result<std::fs::File> {
        self.file.reopen().map_err(|_| Error::LocalIo)
    }
}

fn valid_row(meta: &SegmentMeta, row: HistoryRow, previous: Option<i64>) -> bool {
    let gap = meta.gaps.partition_point(|gap| gap.to_ms <= row.event_ms);
    meta.range.contains(row.event_ms)
        && previous.is_none_or(|value| row.event_ms > value)
        && meta
            .gaps
            .get(gap)
            .is_none_or(|gap| !gap.contains(row.event_ms))
}

fn check_decoded_rows(records: u64) -> Result<()> {
    if records
        .checked_mul(std::mem::size_of::<HistoryRow>() as u64)
        .is_none_or(|bytes| bytes > MAX_DECODED_BYTES)
    {
        Err(Error::Limit)
    } else {
        Ok(())
    }
}

/// Read from a consistent history-only snapshot. The application never copies live SQLite files.
/// Use an application-private staging directory, not a shared sync folder.
pub fn seal(
    directory: &Path,
    policy: &impl ExportPolicy,
    meta: &SegmentMeta,
    snapshot: &mut impl HistorySnapshot,
    budget: Budget<'_>,
) -> Result<SealedSegment> {
    budget.check()?;
    require_export(policy, &meta.series)?;
    meta.validate()?;
    check_decoded_rows(u64::from(meta.records))?;
    let metadata = Meta::from(meta);
    let metadata_bytes = wire::encode(&metadata)?;
    let file = NamedTempFile::new_in(directory).map_err(|_| Error::LocalIo)?;
    let mut db = Connection::open(file.path()).map_err(sql_write)?;
    db.execute_batch(&format!(
        "PRAGMA page_size=4096; PRAGMA max_page_count={}; PRAGMA journal_mode=DELETE;
         PRAGMA application_id={APPLICATION_ID}; PRAGMA user_version=1; {META}; {ROWS};",
        MAX_SEGMENT_BYTES / 4096,
    ))
    .map_err(sql_write)?;
    let tx = db.transaction().map_err(sql_write)?;
    tx.execute("INSERT INTO history_meta VALUES (1, ?1)", [metadata_bytes])
        .map_err(sql_write)?;
    {
        let mut insert = tx
            .prepare("INSERT INTO history VALUES (?1, ?2, ?3, ?4)")
            .map_err(sql_write)?;
        let mut previous = None;
        // Ask for exactly one extra row to detect a lying record count.
        for i in 0..=meta.records {
            budget.check()?;
            match snapshot.next_row()? {
                Some(row) if i < meta.records && valid_row(meta, row, previous) => {
                    insert
                        .execute(params![
                            row.event_ms,
                            row.received_ms,
                            row.available_ms,
                            row.scaled_value
                        ])
                        .map_err(sql_write)?;
                    previous = Some(row.event_ms);
                }
                None if i == meta.records => break,
                _ => return Err(Error::InvalidMetadata),
            }
        }
    }
    tx.commit().map_err(sql_write)?;
    db.close().map_err(|(_, e)| sql_write(e))?;
    let mut source = file.reopen().map_err(|_| Error::LocalIo)?;
    let object = stream(&mut source, &mut io::sink(), MAX_SEGMENT_BYTES, budget)?;
    Ok(SealedSegment {
        entry: Entry {
            object: Reference::new(object),
            meta: metadata,
        },
        file,
    })
}

pub(crate) fn stream(
    input: &mut dyn Read,
    output: &mut dyn Write,
    limit: u64,
    budget: Budget<'_>,
) -> Result<ObjectRef> {
    let mut buffer = vec![0; BUFFER_BYTES];
    let mut sha = Sha256::new();
    let mut size = 0;
    loop {
        budget.check()?;
        let n = input.read(&mut buffer).map_err(|_| Error::LocalIo)?;
        if n == 0 {
            break;
        }
        size += n as u64;
        if size > limit {
            return Err(Error::Limit);
        }
        sha.update(&buffer[..n]);
        output.write_all(&buffer[..n]).map_err(|_| Error::LocalIo)?;
    }
    Ok(ObjectRef {
        hash: Digest(sha.finalize().into()),
        encoded_bytes: size,
    })
}

pub(crate) fn decode(
    path: &Path,
    expected: &SegmentMeta,
    budget: Budget<'_>,
) -> Result<Vec<HistoryRow>> {
    budget.check()?;
    expected.validate()?;
    check_decoded_rows(u64::from(expected.records))?;
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|_| Error::Integrity)?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON; PRAGMA temp_store=MEMORY; PRAGMA cache_size=-512;")
        .map_err(|_| Error::Integrity)?;
    db.set_limit(Limit::SQLITE_LIMIT_LENGTH, MAX_DOCUMENT_BYTES as i32)
        .map_err(|_| Error::Integrity)?;
    let app: i32 = db
        .pragma_query_value(None, "application_id", |r| r.get(0))
        .map_err(|_| Error::Integrity)?;
    let version: i32 = db
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .map_err(|_| Error::Integrity)?;
    if app != APPLICATION_ID || version != 1 {
        return Err(Error::Integrity);
    }
    {
        // Check actual schema before reading queries from an untrusted, self-addressed database.
        let mut stmt = db
            .prepare("SELECT type, name, sql FROM sqlite_schema ORDER BY name LIMIT 3")
            .map_err(|_| Error::Integrity)?;
        let schema = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .map_err(|_| Error::Integrity)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|_| Error::Integrity)?;
        if !schema
            .iter()
            .map(|(t, n, s)| (t.as_str(), n.as_str(), s.as_str()))
            .eq([("table", "history", ROWS), ("table", "history_meta", META)])
        {
            return Err(Error::Integrity);
        }
    }
    let metadata: Vec<u8> = db
        .query_row("SELECT body FROM history_meta WHERE id=1", [], |r| r.get(0))
        .map_err(|_| Error::Integrity)?;
    let metadata: Meta = wire::decode(&metadata)?;
    if &SegmentMeta::try_from(&metadata)? != expected {
        return Err(Error::Integrity);
    }
    let mut result = Vec::with_capacity(expected.records as usize);
    let mut stmt = db.prepare("SELECT event_ms,received_ms,available_ms,scaled_value FROM history ORDER BY event_ms LIMIT ?1")
        .map_err(|_| Error::Integrity)?;
    let rows = stmt
        .query_map([expected.records + 1], |r| {
            Ok(HistoryRow {
                event_ms: r.get(0)?,
                received_ms: r.get(1)?,
                available_ms: r.get(2)?,
                scaled_value: r.get(3)?,
            })
        })
        .map_err(|_| Error::Integrity)?;
    for row in rows {
        budget.check()?;
        let row = row.map_err(|_| Error::Integrity)?;
        if result.len() >= expected.records as usize
            || !valid_row(
                expected,
                row,
                result.last().map(|previous: &HistoryRow| previous.event_ms),
            )
        {
            return Err(Error::Integrity);
        }
        result.push(row);
    }
    if result.len() != expected.records as usize {
        return Err(Error::Integrity);
    }
    Ok(result)
}

pub(crate) fn sql_write(error: rusqlite::Error) -> Error {
    match error.sqlite_error_code() {
        Some(rusqlite::ErrorCode::DiskFull | rusqlite::ErrorCode::TooBig) => Error::Limit,
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked) => {
            Error::Busy
        }
        _ => Error::LocalIo,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, Instant};

    #[test]
    fn encoded_and_decoded_limits_are_checked_at_and_above_boundary() {
        let cancelled = AtomicBool::new(false);
        let budget = Budget {
            deadline: Instant::now() + Duration::from_secs(10),
            cancelled: &cancelled,
        };
        let max_rows = MAX_DECODED_BYTES / std::mem::size_of::<HistoryRow>() as u64;
        assert_eq!(check_decoded_rows(max_rows), Ok(()));
        assert_eq!(check_decoded_rows(max_rows + 1), Err(Error::Limit));
        assert_eq!(check_decoded_rows(u64::MAX), Err(Error::Limit));
        let mut exact = io::repeat(42).take(MAX_SEGMENT_BYTES);
        assert_eq!(
            stream(&mut exact, &mut io::sink(), MAX_SEGMENT_BYTES, budget)
                .unwrap()
                .encoded_bytes,
            MAX_SEGMENT_BYTES
        );
        let mut oversized = io::repeat(42).take(MAX_SEGMENT_BYTES + 1);
        assert_eq!(
            stream(&mut oversized, &mut io::sink(), MAX_SEGMENT_BYTES, budget),
            Err(Error::Limit)
        );
    }
}
