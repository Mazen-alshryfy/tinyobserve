# Self-metrics are written straight to the metrics store

tinyobserve records counts about its own ingest and writes them as metrics under the service `tinyobserve`. The counts are kept in memory by `Ingest` and flushed every 60 s by a `SelfMetrics` use case through the `MetricStore` port (ADR 0003). The flush does not go through OTLP or `Ingest`, so a broken ingest path still reports, and tinyobserve's own points are never set aside, refused or counted. There is no feedback loop.

1. **Counted in `Ingest`.** `Ingest` (crates/telemetry) owns atomic counters, read as `IngestCounts`. A refused Batch is counted per domain `Error` variant: `disk_full`, `storage_unavailable`, `write_failed` and `timestamp_out_of_range`. A set-aside record is counted per reason: `unsupported_point_kind` (exponential histogram and summary points) and `invalid_span_id`. Set-aside records are counted when the Batch is accepted and never when it is refused. A Batch with only set-aside records is accepted with nothing to commit, so it is counted even while the disk gate is full. Each refused attempt counts, so a Batch that the collector retries counts each time.
2. **Adapter refusals are not counted.** The OTLP adapter refuses before the domain sees the Batch: 401, 404, 405, 413, 415, 400 on decode, 408, and 503 for too many requests in flight. None of these is counted.
3. **Two metrics.** `tinyobserve.ingest.set_aside` (unit `{record}`) and `tinyobserve.ingest.refused` (unit `{batch}`). Both are monotonic, cumulative Int Sums whose start time is the process start. Each flush writes one point per known reason, zeros included, with a single label `reason`. There is no `signal` label. The resource attribute is `service.name = tinyobserve`.
4. **Flushed every 60 s, first flush one interval after start.** Nothing is written at startup.
5. **Skipped while the disk gate is full.** ADR 0011 says nothing is written when the gate is full. The cumulative values catch up on the first flush after space is freed.
6. **Later self-metrics join the same flush.** Disk use and stored size (story #132) are added as more points in this flush.

Consequences:

- A crash or a kill loses up to 1 minute of counts. Counts reset on restart, and the start time of the Sums moves with them.
- The flush shares the writer queue with ingest. A successful flush resets the consecutive write failure counter of ADR 0010, as a successful ingest write does.
- Each flush writes 6 points (4 refused reasons and 2 set-aside reasons), so about 8,640 points per day (6 points x 1440 flushes). They are kept for `metrics_retention_days` like other metrics.
- Refusals made by the OTLP adapter are invisible in these metrics.

## Considered Options

- **OTLP loopback**: rejected. It fails when the ingest path fails, and its own points could be refused and counted, which can loop.
- **Delta temporality**: rejected. A skipped flush would lose the counts of that interval.
- **A write per event**: rejected. The write cost is too high on a 1/8 OCPU VM.
- **A separate file**: rejected. The metrics would not be queryable or retained like other metrics.
- **Writing through a full gate**: rejected. It breaks ADR 0011.
