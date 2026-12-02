# A group with no data goes to a no_data Alert state

Amended by ADR 0017: applies to metric Monitors only; a log Monitor never goes to `no_data`.

A Monitor with `no_data = true`, the default, now moves a group that has no data to the state `no_data`. This amends ADR 0007, where a group missing from the result kept its state. That rule now holds only when `no_data = false`.

1. **The state.** `no_data` is stored as text in the same column as `ok` and `firing`, so the schema does not change. An older binary that reads a `no_data` row fails at startup, so do not downgrade after a `no_data` Alert exists.
2. **What no data means.** A group has no data when the query succeeds and the group is absent from the Step or has no value in it. A failing query never means no data: it is retried as before. A Monitor without `by` has one implicit group, so it goes to `no_data` even if its metric never reported.
3. **Start guard.** Only Steps that start after the Monitor was first tracked are judged: at the first tick of the process, when it was added by a reload, or when its query was edited. A restart or an added Monitor is not judged on a Step that began before it. A new ungrouped Monitor whose metric never reports goes to `no_data` at its first judged Step. This is intended, and `no_data = false` opts out.
4. **Transitions.** `for` does not apply: one empty Step is enough. Leaving `no_data` goes to `ok`, which sends a recovery Notification, or to `firing` when `for` holds. With `for` above 1, a returning hot group goes `no_data`, `ok`, then `firing`, so a recovered Notification can come before the firing one. This is accepted.
5. **Notifications.** `Notification::is_firing` now means "not ok". A `no_data` Notification has high priority and the title `<monitor> no data: <labels>`. The labels are decoded from the group key.
6. **Forgetting.** DECISION: a grouped Alert that stays in `no_data` for 7 days is forgotten, silently, and its change history is kept. The delay is a fixed constant and is not configurable. A group that returns afterwards is a new Alert, so it only notifies when it fires. An ungrouped Alert is never forgotten. The clock starts at the last change and is restored from the stored time, so a restart does not extend it. With `no_data = false` nothing is forgotten.
7. **Limits.** Points that arrive late can cause a false `no_data` followed by a recovery, so `step_secs` should be above the export interval. The number of tracked groups follows label churn, and each group costs one small entry in memory.

## Considered Options

- **Applying `for` to `no_data`**: rejected. A silent source is a fault to report early, and a delay hides it.
- **A per-Monitor forget setting**: rejected. A fixed 7 days is enough and adds no config.
- **Forgetting ungrouped Alerts**: rejected. The only Alert of a Monitor would vanish and hide a source that stays silent.
- **Treating a failing query as no data**: rejected. A storage fault would page for every Monitor.
- **A labels column instead of decoding the key**: rejected. It needs a schema change, and the key already holds the labels.
- **No start guard**: rejected. Every restart or new Monitor would raise false `no_data` Alerts.
