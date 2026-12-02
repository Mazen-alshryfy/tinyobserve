# Retention and the disk cap delete whole UTC day files

Old data is deleted by age (Retention) and, when the disk is nearly full, by a disk cap. Both delete whole day files and never rows, which follows from ADR 0001. They apply to the telemetry day files only: `alerting.sqlite` is outside both (ADR 0007).

1. **Retention.** `[telemetry]` sets `logs_retention_days` (7), `metrics_retention_days` (30) and `traces_retention_days` (7). Zero is refused at startup. One pass runs at startup before listening, then every hour. A day is deleted when its whole day is older than the cutoff. The day comes from the file name in UTC, never from the file time.
2. **Clock guard.** If a pass would delete every day file of a Signal, it deletes nothing and logs `retention refused`. Day files dated after today are ignored.
3. **Disk cap.** `disk_cap_percent` (80, from 1 to 99) is the share of the filesystem holding `storage.data_dir` that may be used, measured with `statvfs` like `df`. It is checked at startup before listening, then every 10 seconds. Above the cap, tinyobserve deletes the oldest UTC day across all signals, from every signal that has it, and measures again until usage is at or under the cap. It never deletes today or later days. It also keeps the newest stored day across all signals when that day is more than 1 day behind today, which points at a forward clock jump. It then deletes nothing and logs `disk cap refused`, once until something is deleted again. Right after UTC midnight the newest day is yesterday, so the cap can still delete it.
4. **The gate.** Ingest reads a cached gate and never calls `statvfs`. The gate starts closed. It closes before the first deletion and opens only after a measurement at or under the cap. A failed measurement keeps the previous state: an open gate stays open and a closed one stays closed. Counters that cannot describe a real filesystem, such as zero blocks, are a failed measurement. So a persistent `statvfs` failure keeps ingest refused after a start.
5. **When only today, or a newest stored day that is more than 1 day behind today, is left** and the disk is still above the cap, the gate stays closed. Ingest answers 503 with OTLP code 14 and `Retry-After: 10` before it reads or decodes the Batch body, and nothing is written. The check comes after the 401, 415 and 413 checks and before the in-flight limit, which would answer `Retry-After: 1`. The gate is checked again before the commit because it can close mid-request. Ingest resumes by itself on the first tick that measures under the cap.
6. **Deletion order.** The main file goes first, then its sidecar files, so a crash leaves at most orphan sidecars. Opening a day clears stale sidecars. One lock covers a whole search against a whole deletion pass.

Consequences:

- Ingest can pass the cap by up to one 10 second tick.
- A forward clock jump can make real days eligible for deletion. For the disk cap this only happens while the disk is truly above the cap, and the newest stored day is kept when it is more than 1 day behind today.
- The disk cap can delete the last days of a Signal when another Signal has a newer day, because it is the safety net for stale data that Retention refuses to delete. It never deletes the newest stored day of all Signals when that day is more than 1 day behind today, so in that case, with the disk above the cap, the gate stays closed until the operator frees space.
- Run only one tinyobserve process per data directory. The lock lives in the process and nothing enforces this.

## Considered Options

- **Keeping the last days of a Signal when the cap is hit**: rejected. Retention refuses to delete every day of an idle Signal, so stale data could stay on a nearly full disk.
- **Deleting every day before today when the cap is hit**: rejected. A forward clock jump makes every real day older than today, so the cap would delete them all.
- **Always keeping the newest stored day**: rejected. Right after UTC midnight it would keep yesterday, leave the gate closed and need an operator.
