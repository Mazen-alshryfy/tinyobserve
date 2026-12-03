# Summaries are their own metric kind

Amends ADR 0005 and ADR 0014. OTLP summaries were set aside, so a Go or Prometheus-bridged service lost them. They are now stored (story #238, decision #86).

1. **A fourth kind.** A Summary is a Series kind with stored discriminant 4 and temporality 0. A Point holds one blob in the layout of the OTLP `SummaryDataPoint`: count, sum and the `(quantile, value)` pairs as sent. Count and sum are cumulative, since OTLP summaries have no temporality.
2. **Quantiles.** `p50`, `p95` and `p99` read the stored 0.5, 0.95 and 0.99 quantile exactly. Any quantile from 0 to 1 is accepted as `{quantile = q}` (#239), and the three names are shortcuts for it. The match is exact on the parsed double, with -0 equal to 0. Quantiles can't be merged exactly, so several points or Series in one Step or Group give the largest value. A summary without the asked quantile fails the query with a 400 error that lists the quantiles it has. A Monitor on it fails at every evaluation.
3. **Average and rate.** `avg` is the increase of the sum over the increase of the count in the Step, like Prometheus `rate(_sum) / rate(_count)`. `rate` is the increase per second of the count. Both need a previous point, as `rate` does for a Sum, and use its reset rules: a changed start time or a smaller count. A Step with no new observation is `null`, and a non-finite sum is left out.
4. **Other aggregations.** `sum`, `min`, `max` and `last` fail on a summary. A query whose Series mix summaries with other kinds fails, and the message says to add filters. The messages for `rate` and the percentiles now name summaries.
5. **Ingest.** The OTLP adapter decodes summary points. Only exponential histogram points are set aside and counted as `unsupported_point_kind`.
6. **UI.** A summary rate is labelled `per second`, because it counts observations and has no unit per second.

Consequences:

- After a downgrade, an older binary fails a names listing or a query that covers a day file with kind 4, with `corrupt metrics row: kind`.
- A Batch that mixes summaries with other kinds, first sent to an older binary and retried after the upgrade, gets a different content key (ADR 0016). Its other rows can be stored twice. We accept it, with no migration.
- Summary points set aside before the upgrade stay lost.

## Considered Options

- **A Prometheus-style split into `_sum`, `_count` and quantile Series**: rejected in #86. It breaks the one-metric-one-Series model and loses the pairing of the quantile values of one Point.
- **Keep setting summaries aside**: rejected. The data is lost for services that only export summaries.
- **Interpolate a missing quantile**: rejected. A client-side quantile is exact, and an interpolated value would look like one.
- **Merge summary and histogram quantiles**: rejected. Summary quantiles can't be merged exactly, and a Query that mixes the two kinds is refused.
