# Terminal SQLite journal

`SqliteJournal::open(path)` opens a local database on one dedicated worker. The
`Journal` and `RecoveryJournal` ports are in `terminal_application::journal`.
Calls may block for completion: call from a runtime task, not the rendering
thread. A full command queue returns `QueueFull` before accepting the command;
the caller must apply backpressure or retry, not discard input. Pages stop at
the requested row count or a byte budget. Continue to the first empty page.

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
  These settings prioritize durability; they are not a performance claim.
  Representative latency/throughput and checkpoint measurements remain a
  deployment benchmark.
