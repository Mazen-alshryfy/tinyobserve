# Self-metrics are written straight to the metrics store

Amended by ADR 0022: `unsupported_point_kind` counts exponential histogram points only.

tinyobserve records counts about its own ingest, plus its disk use and stored size, and writes them as metrics under the service `tinyobserve`. The counts are kept in memory by `Ingest` and flushed every 60 s by a `SelfMetrics` use case through the `MetricStore` port (ADR 0003). The flush does not go through OTLP or `Ingest`, so a broken ingest path still reports, and tinyobserve's own points are never set aside, refused or counted. There is no feedback loop.

1. **Counted in `Ingest`.** `Ingest` (crates/telemetry) owns atomic counters, read as `IngestCounts`. A refused Batch is counted per domain `Error` variant: `disk_full`, `storage_unavailable` and `write_failed`. A set-aside record is counted per reason: `unsupported_point_kind` (exponential histogram and summary points), `invalid_span_id` and `out_of_window` (a log record, point or span whose timestamp is older than the Retention of its Signal, more than 1 hour after receipt, or above `i64::MAX`). Log records can be set aside too. Set-aside records are counted when the Batch is accepted and never when it is refused. The OTLP adapter logs one warning line per Signal per minute for out-of-window records. Through the OTLP server, every Batch is refused before its body is read while the disk gate is full and counted as `disk_full`, including empty, all-set-aside and malformed ones, so their set-aside records are not counted. Direct `Ingest` calls keep their empty-input semantics. Each refused attempt counts, so a Batch that the collector retries counts each time.
2. **Most adapter refusals are not counted.** The OTLP adapter refuses before the domain sees the Batch: 401, 404, 405, 413, 415, 400 on decode, 408, and 503 for too many requests in flight. None of these is counted. The early 503 for a full disk gate is the exception: the adapter makes it through `Ingest::refuse_if_full`, so it is counted as `disk_full`.
3. **Two counters.** `tinyobserve.ingest.set_aside` (unit `{record}`) and `tinyobserve.ingest.refused` (unit `{batch}`). Both are monotonic, cumulative Int Sums whose start time is the process start. Each flush writes one point per known reason, zeros included, with a single label `reason`. There is no `signal` label on these. The resource attribute is `service.name = tinyobserve`.
4. **Flushed every 60 s, first flush one interval after start.** Nothing is written at startup.
5. **Skipped while the disk gate is full.** ADR 0011 says nothing is written when the gate is full. The cumulative values catch up on the first flush after space is freed.
6. **Disk use and stored size are gauges in the same flush.**
   - `tinyobserve.disk.used` (unit `%`, 0 to 100, no labels) is the last percent that `DiskCap` measured. It is the same fraction the cap compares with `disk_cap_percent`, and it can be up to 10 s old. There is no point before the first measurement or after a failed one.
   - `tinyobserve.storage.size` (unit `By`, label `signal` with `logs`, `metrics` or `traces`) is the size of the owned day files, including the `-wal`, `-shm` and `-journal` sidecars and future-dated days. It is read on the storage reader thread at each flush: one readdir per signal directory and one stat per owned file, about 50 stats per minute at default retention. A failed read omits only these 3 points.
   - Gauges have start time 0. Both are skipped while the gate is full, as in item 5. Gauges are not backfilled, while the cumulative counters catch up.

Consequences:

- A crash or a kill loses up to 1 minute of counts. Counts reset on restart, and the start time of the Sums moves with them.
- The flush shares the writer queue with ingest. A successful flush resets the consecutive write failure counter of ADR 0010, as a successful ingest write does.
- Each flush writes up to 10 points (6 sums, 1 disk and 3 sizes), so up to about 14,400 points per day (10 points x 1440 flushes). They are kept for `metrics_retention_days` like other metrics.
- There is no disk point while the disk is above the cap, so a chart shows a gap exactly when the cap acts.
- The size read waits behind searches on the storage reader. Its queue is bounded, and a full queue omits the size points for that flush.
- `alerting.sqlite` is not part of the stored size.
- Refusals made by the OTLP adapter are invisible in these metrics, except the disk full refusal, which is counted.
- A server clock that is badly wrong sets aside good records. It is visible in `out_of_window`.
- A retry that crosses the +1 hour boundary or the retention cutoff can see a different accepted subset. The content key of ADR 0016 may then differ, and some rows can be stored twice. The case is narrow and is documented, not fixed.

## Considered Options

- **OTLP loopback**: rejected. It fails when the ingest path fails, and its own points could be refused and counted, which can loop.
- **Delta temporality**: rejected. A skipped flush would lose the counts of that interval.
- **A write per event**: rejected. The write cost is too high on a 1/8 OCPU VM.
- **A separate file**: rejected. The metrics would not be queryable or retained like other metrics.
- **Writing through a full gate**: rejected. It breaks ADR 0011.
- **A separate statvfs call**: rejected. ADR 0011 already measures the disk every 10 s.
- **Cached per-day sizes**: rejected. The cache can drift from the files, and the gain is not measurable.
- **SQLite `page_count`**: rejected. It opens connections and misses the WAL.
- **Size deltas pushed by ingest**: rejected. They drift from the real files.
- **Refusing the whole Batch with a 400 for a bad timestamp**: rejected. One bad record, often from a broken clock, then loses every good record of the Batch, and the collector drops it.
- **Clamping a bad timestamp to the receipt time**: rejected. It stores a wrong time as if it were right, and hides the clock fault.
