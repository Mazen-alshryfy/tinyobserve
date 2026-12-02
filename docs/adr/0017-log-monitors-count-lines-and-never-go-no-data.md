# A log Monitor counts matching lines and never goes to no_data

A Monitor can now watch logs. Its value for a Step is the number of log lines that match its filters, and each group of the `by` labels has one Alert, as for a metric Monitor (ADR 0007). A count of 0 is data, so a log Monitor never goes to `no_data` (ADR 0009 applies to metric Monitors only).

1. **Shape.** `query.signal` is `metrics` or `logs`. When it is absent the query is a metric query, so every existing config keeps working. A log query has these optional filters: `service` (the `service.name` resource attribute), `min_severity` (`trace`, `debug`, `info`, `warn`, `error` or `fatal`), `attributes` and `text`. It also has `by` and a required `step_secs`. There is no `aggregation`: the value is the count. A key of the other signal is refused, and the message names the Monitor, for example `alerting.monitors[0] unknown field`.
2. **Counting.** The `LogStore` port has a `count` method, and `Search::log_counts` validates the range and the `by` keys like a metric read before calling it. The filters are the ones of the log search, with `min_severity` mapped to the lowest severity number of its level. A record without a severity never matches a minimum. The domain type `LogCounter` builds the groups from matching records. A `by` label is the record attribute, or the resource attribute when the record has none, as for metrics.
3. **Cap.** One evaluation produces at most 100 groups. A record that would start the 101st group fails the read with `InvalidQuery`, so the evaluation fails and the state stays unchanged.
4. **Reader and deadline.** The count runs on the shared reader thread (ADR 0007), with one statement deadline for the whole read, as for a metric read. For each day file in the range it selects the rows that pass the time range and the severity predicate, decodes each one and feeds the counter. The service, the attributes and the text are not indexed, so they are checked after decoding.
5. **No no_data.** A log Monitor never judges `no_data`, has no start guard and forgets no group by age. `no_data` in its config is accepted and ignored. This is the product decision of 2026-12-01: a service that logs nothing is a count of 0, and the condition decides if that matters.
6. **Known groups.** The groups of a log Monitor are its stored Alerts: the evaluator loads them from the alert store at start and updates them after each evaluation. Each known group absent from the count is judged with 0. So a firing group recovers when its lines stop, a `<` condition can fire for a group that went quiet, and this also holds after a restart. A Monitor without `by` always judges its one group `{}`, with 0 when nothing matched. Groups are kept until the Monitor is removed or its query is edited, signal included. They are never forgotten by age.
7. **Late lines.** A line that arrives after its Step was evaluated is not counted, so the last Step can undercount. Keep `step_secs` above the interval at which the sources export.

Cost, measured with an ignored test, `count_logs_cost`, on an Apple M4 (arm64), in a release build. The data was 360,000 records in one day file, which is 100 lines per second for 1 hour. Times are the median of 3 runs:

| Window | Filtered (service and severity at least error) | Unfiltered, every row decoded |
|---|---|---|
| 60 s | 0.9 ms | 6.3 ms |
| 300 s | 3.8 ms | 31 ms |
| 3600 s | 46.3 ms | 371 ms |

A decoded row costs about 1 microsecond. The peak resident memory of the whole test, which includes generating and writing the data, was 255 MiB.

This was not measured on the target VM (x64, 1 GB of memory, 1/8 OCPU). A 1/8 OCPU share is expected to be several times slower than the numbers above. Keep `step_secs` small and the filters selective. An unfiltered 3600 s Step on a busy service can reach the 10 s deadline. A count that times out fails that tick, and the state stays unchanged. The reader is shared with the API and the metric reads, so a long count delays them.

Consequences:

- Memory and work grow with each label value seen between edits, so a high-cardinality attribute is a bad `by` label. Forgetting a group would break the 0 rule for `<` conditions, so a cleanup needs its own design.
- The count scans and decodes every row of the window that passes the severity predicate. A selective `service` does not make the read cheaper, only the severity does.
- A log Monitor has no way to tell a silent source from a healthy one, other than a `<` condition on the count.

## Considered Options

- **Paging through the log search**: rejected. A page has at most 1000 records and a budget, and a Step would need many round trips through the reader queue.
- **A SQL `GROUP BY`**: rejected. The attributes are stored as encoded blobs, and the filters live in the domain.
- **A `no_data` state for log Monitors**: rejected by the product decision above. A count of 0 is data.
- **Forgetting groups that stay at 0**: rejected for now. It would break the 0 rule for `<` conditions.
