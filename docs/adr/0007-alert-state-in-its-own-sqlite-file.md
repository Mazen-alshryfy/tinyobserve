# Alert states are kept in their own SQLite file

Amended by ADR 0009 and ADR 0017: an Alert can also be `no_data`. With `no_data = true`, the default, a group absent from the result goes to `no_data`. A log Monitor never does (ADR 0017).

A Monitor is evaluated against the last complete Step of its query, and each group of the `by` labels has one Alert, either `ok`, `firing` or `no_data`. A restart must not lose an Alert state or a pending Notification, and must not record the same change twice. Delivery is at least once: a crash after the Connector accepted a Notification and before it is marked delivered sends it again. The states live in `<storage.data_dir>/alerting.sqlite`, a file that retention and the disk cap never touch. It uses WAL, `synchronous=FULL` and `PRAGMA user_version=3`. An `alerts` table holds one row per (monitor, group) with the state and the time of its last change. A `changes` table holds one row per state change and has no foreign key, so history survives when an Alert is forgotten. Version 3 adds `notifications.from_state`, the state a Notification changed from. Opening an older file adds the column and fills it from the matching `changes` row.

Evaluation rules:

- Each evaluation reads exactly one Step: the last complete Step aligned on the epoch. With a step of `s` ns, the window is `[now/s*s - s, now/s*s)`. This is the bucket the metrics page shows at the same timestamp. The evaluation is skipped if the subtraction underflows.
- Memory keeps the end of the last evaluated Step for each Monitor. If the window end has not moved, nothing is queried and the streak does not change. So `for` counts distinct Steps. The value is set only after a successful evaluation.
- An Alert is identified by the Monitor name and the group. The group is canonical JSON of the `by` labels with sorted keys. Each value carries a type tag so that an absent label, an empty value, the string `"1"`, the integer 1 and the double 1.0 stay distinct. It is a storage identity, not a display format.
- A condition that holds adds one to the streak, and the Alert goes from `ok` to `firing` when the streak reaches `for`. A condition that does not hold sets the streak to 0 and the state to `ok` at once. NaN never holds. With `no_data = false`, a group missing from the result keeps its state and its streak is 0. With `no_data = true`, ADR 0009 applies.
- Only states are stored. The streak is in memory, so a restart can delay firing by at most `for - 1` Steps. It never loses or duplicates a change, because each change is a compare-and-set on the stored state. A write happens only when an Alert is created or changes state.
- Memory is updated only after the store accepts the change. A query or store error leaves the state, streak and last Step untouched, and the next due tick retries.
- A removed or renamed Monitor has its `alerts` rows forgotten and its `changes` rows kept, with no notification. A rename is a removal plus a new Monitor.
- A change to the query of a Monitor (signal, metric, log filters, attributes, `by`, aggregation or step) in the running process forgets its Alerts silently and resets its streaks. A change to only the condition, `for`, interval, `no_data` or Connectors keeps the states and resets the streaks.
- Alerting reads share the telemetry reader thread. The read queue grows from 4 to 5 slots for one alerting read next to the API reads, and a metric read or a log count gets one deadline for the whole read.

Consequences:

- Retention and the disk cap cannot delete an Alert state. The file must be backed up with the data directory.
- A point that arrives after its Step was evaluated is not seen. There is no evaluation lag.
- A query change combined with a restart keeps the old states, because the change is detected in the process only.
- History is pruned: Alert changes and failed Notifications older than 30 days are deleted.

## Considered Options

- **States in the telemetry day file**: rejected. Retention deletes the file whole, and the state with it.
- **A dedicated reader thread for alerting**: rejected. One more queue slot on the shared thread is enough for one evaluation at a time.
- **Persisting the streak**: rejected. It costs a write on every evaluation, and the only gain is no delay after a restart.
- **Keeping the Alerts of a removed Monitor**: rejected. They would stay `firing` forever with nothing to resolve them.
