# Terminal SQLite journal

`SqliteJournal::open(path)` opens a local database on one dedicated worker. The
`Journal` and `RecoveryJournal` ports are in `terminal_application::journal`.
Calls may block for completion: call from a runtime task, not the rendering
thread. A full command queue returns `QueueFull` before accepting the command;
the caller must apply backpressure or retry, not discard input. Pages stop at
the requested row count or a byte budget. Continue to the first empty page.

One open store admits at most nine concurrent calls (eight waiting, one
executing) and reserves at most 32 MiB for their combined transport. The
reservation starts before copying the input and lasts until the caller
receives the result. It covers keys, payloads, vector capacity and up to
1,024 diagnostic bytes per call. Reads reserve space for their largest
permitted reply. The byte limit can therefore reject work even when a queue
slot is free. Caller buffers, returned results, fixed channel overhead and
SQLite's internal allocations are separate. See V227–228 for measurements.

- Use the full source/route, partition and normalization lineage as the stream
  identity. Keep ingest sequences contiguous; corrections/finalizations get
  new sequences and preserve earlier revisions. A legacy `Record` carries no
  evidence of availability. `KnownAt` does not expose unknown availability.
- Capture `cursor` and set `HistoryRange::ingested_through` for a stable
  historical view during live append. This is a local ingest boundary, not a
  provider barrier or proof of coverage. The runtime computes compatibility,
  coverage, fallback, readiness and history-to-live handoff.
- Persist versioned application state/snapshot/coverage in the checkpoint
  payload. Commit the applied cursor and outbox with it after the input is
  durable. Keep LIVE, REPLAY and staging on distinct projection namespaces.
- Read only the active namespace with the corresponding notification sink.
  Reuse a stable effect ID across retries and generations, and acknowledge after
  successful delivery. After send but before acknowledgement, delivery is
  at-least-once: a sink must deduplicate by namespace and ID. Delivered IDs are
  retained to keep replays from republishing them.
- SQLite v1 uses an application ID and schema version; unknown versions and
  foreign nonempty databases are rejected. SQLite holds the OS-backed exclusive
  lock for the connection lifetime. Do not copy/move the database or open it with
  another SQLite client while owned; use a local filesystem with SQLite locking.
- Policy: WAL, `synchronous=FULL`, auto-checkpoint at 1,000 pages and a 16 MiB
  post-checkpoint retained journal size target (not a hard WAL growth limit).
  `sqlite_policy_and_wal_checkpoint_survive_reopen` reads these values on the
  worker connection, commits input and checks checkpoint progress before and
  after reopening. Run `python -B TESTS/performance/history_profiles.py
  --profile backfill` on Windows for the bounded synthetic history workload.
