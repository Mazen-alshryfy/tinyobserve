# Memory budget

This page describes a repeatable test that runs tinyobserve in a container limited to 1 GB of memory and 1/8 of a CPU, feeds it a steady load of logs, metrics and traces, and checks two things. tinyobserve stays within a memory budget of 200 MiB, and it keeps every record that the collector confirmed. The test is the script `scripts/memory-proof.sh`.

## 1. Results

The table shows the one-hour run of commit `06edcf6`, which is main at `e58c1ed` plus this change. It is the output of `scripts/memory-proof.sh` with the default duration. Both verdicts passed.

| Item | Value |
| --- | --- |
| Date | 2026-12-02 |
| Commit | `06edcf6d2a9d421dfeb6da060fb62dca55bb882a` |
| Host and Docker runtime | Apple silicon Mac (arm64), 10 CPUs, 16 GB, OrbStack with Docker Engine 29.8.2, kernel 7.2.12, cgroup v2 (cgroupfs) |
| Duration | 3600 s of load, plus drain and a 70 s flush wait |
| `memory.peak` | 94.9 MiB (budget 200 MiB), `oom_kill` 0 |
| Max anon | 7.4 MiB |
| Max file (page cache) | 24.6 MiB in the 10 s samples, 60.4 MiB at the final read |
| `docker stats` memory, max | 13.3 MiB (collector: 118.0 MiB, outside the limit) |
| Average CPU cores | 0.0176 of the 0.125 allowed, peak 5.9% in `docker stats` |
| Throttled periods | 486 of 34562 (1.41%), 21.4 s throttled in the hour |
| Achieved rates (logs/s, points/s, spans/s) | 100.0, 166.7, 50.0 |
| Logs: sent, stored distinct, duplicates, `send_failed` | 360035, 360035, 0, 0 |
| Metric points: sent, stored distinct, duplicates, `send_failed` | 600020, 600020, 0, 0 |
| Spans: sent, stored distinct, duplicates, `send_failed` | 180040, 180040, 0, 0 |
| Series named `gen` | 10031 |
| Volume footprint (`du`) and `tinyobserve.storage.size` | 127280 KiB (about 124.3 MiB); logs 43.0 MB, metrics 40.8 MB, traces 46.5 MB |
| Self-metrics: refused, set aside | all 0 |
| Memory verdict | PASS, clean stop with exit code 0 and `OOMKilled` false |
| Data verdict | PASS |

Two notes on the numbers. The 94.9 MiB peak is mostly page cache, not process memory: anon stayed at 7.4 MiB or less. The peak is higher than the largest value in the 10 second samples (33.3 MiB), so it was reached between two samples, and the final read shows 60.4 MiB of file cache. An earlier one-hour run on the same code before the latest merge of main gave a peak of 85.1 MiB, anon 7.4 MiB and the same data result. Both figures are far below the budget. Second, the machine ran other workloads during the hour (other builds and test runs), so the CPU numbers include contention. tinyobserve is capped at 1/8 CPU in any case, and it was throttled in 1.41% of the periods.

## 2. The load

The script starts 20 sources. Each source is three `telemetrygen` containers, one for logs, one for metrics and one for traces, and all three use the same `service.name`, `src-01` to `src-20`. The 60 containers send OTLP over gRPC to one OpenTelemetry Collector.

| Signal | Rate per source | Total |
| --- | --- | --- |
| Logs | 5 records per second | 100 records per second |
| Metrics | 8.3333 points per second, each Series seen once per minute | about 10,000 Series, 167 points per second |
| Traces | 2.5 Spans per second | 50 Spans per second |

The metric load uses `--unique-timeseries` with a 60 second window. Each source then sends about 500 distinct Series, and every Series gets one Point per minute. Many Series with few Points each is the shape that stresses the series table most, so the test uses it on purpose.

The collector sits between the generators and tinyobserve, as in section 4 of [install.md](install.md). It batches with `send_batch_size` 1024 and `send_batch_max_size` 2048, and exports with `otlphttp`, protobuf encoding and the ingest token. One difference: the sending queue is in memory, because the test container has no queue directory. The collector's own `sent` counters are the reference for what tinyobserve confirmed.

The generators run for the duration given to the script (3600 seconds by default). After they stop, the script waits until the collector queue is empty and its `sent` counters stop changing, then waits 70 more seconds so that one flush of the self-metrics covers the whole run.

## 3. How it is measured

The script builds the image from the `Dockerfile`, then starts tinyobserve with `--memory=1g`, `--memory-swap=1g` and `--cpus=0.125`, with no restart policy. A small helper container shares the host cgroup namespace and reads the cgroup v2 files of the tinyobserve container. Before the load starts, the script reads `memory.max`, `memory.swap.max` and `cpu.max` and stops unless they are 1073741824, 0 and `12500 100000`.

Every 10 seconds the script records these values in `samples.csv`:

- `memory.current` is everything charged to the cgroup now.
- `memory.peak` is the highest `memory.current` since the container started.
- `anon` (from `memory.stat`) is memory that belongs to the process, such as heap and stacks.
- `file` (from `memory.stat`) is page cache. The kernel can reclaim it under pressure, but it counts in `memory.current` and `memory.peak`.
- `oom_kill` (from `memory.events`) counts kills by the kernel.
- `cpu.stat` gives CPU time (`usage_usec`) and throttling (`nr_periods`, `nr_throttled`, `throttled_usec`).
- `docker stats` gives memory and CPU of tinyobserve and the collector. Docker subtracts inactive file cache, so its number is lower than `memory.current`.

The script reads the peak just before the graceful stop, because the cgroup disappears when the container stops. It checks the shutdown itself through exit code 0 and `OOMKilled` false.

The memory verdict is strict. It passes only when `memory.peak` is at most 200 MiB, `oom_kill` is 0, and a graceful `docker stop` ends with exit code 0 and `OOMKilled` false. The script prints anon next to the peak. When the peak is above 200 MiB but anon is not, the script says that page cache alone caused it, so the reader can judge that case.

After the load, the script also reads the self-metrics of tinyobserve through `POST /api/metrics/query` (see [ADR 0014](adr/0014-self-metrics-are-written-straight-to-the-metrics-store.md)): `tinyobserve.ingest.refused`, `tinyobserve.ingest.set_aside`, `tinyobserve.storage.size` and `tinyobserve.disk.used`. A metric that is missing counts as 0 and the summary says so.

## 4. What no confirmed data lost means

A record is confirmed when the collector exported it and got a 2xx response. The collector counts these in `otelcol_exporter_sent_log_records`, `otelcol_exporter_sent_metric_points` and `otelcol_exporter_sent_spans`.

After the load and the drain, the script runs the three API queries below for the source `src-01`, then stops tinyobserve gracefully. Each query must return data.

- `POST /api/logs/search` with `service` and `limit` 1.
- `POST /api/traces/search` with `service` and `limit` 1.
- `POST /api/metrics/query` for the metric `gen`, filtered on `service.name`.

Then the helper opens every day file of each signal in read-only mode and counts distinct stored identities, summed over all day files:

- Logs: distinct `time`, `body` and `resource_attributes`.
- Metric points: distinct Series and time, for Series named `gen`.
- Spans: distinct `trace_id` and `span_id`.

The data verdict passes only when all of these hold. The script prints each check with its numbers.

- For all three signals, the distinct stored count is at least the confirmed count.
- The API queries returned data.
- The collector drained: after the generators stop, its queue is empty and its `sent` counters stop changing within 600 seconds, and both are still true after the 70 second flush wait. A timeout fails the verdict.
- Every generator container exited with code 0.
- For each signal, the collector confirmed at least 90% of the target rate over the run duration: 100 logs per second, 166.7 metric points per second and 50 Spans per second. This stops a run with a weak load from passing.
- The number of Series named `gen` in the largest day file is between 9000 and 11000. A run that crosses UTC midnight splits Series over two files, so the script takes the largest file, not the sum.

Delivery is at least once, because the collector retries. [ADR 0016](adr/0016-a-retried-batch-is-stored-once.md) makes tinyobserve store a retried Batch once, except for records that have no timestamp, so duplicates are not expected in this test. The script reports duplicates as raw rows minus distinct rows. Duplicates are not a failure, but they can hide a lost record, so the summary prints them next to the counts.

The summary prints a `WARNING` line when `send_failed` is above 0, when `tinyobserve.ingest.refused` is above 0, or when `tinyobserve.ingest.set_aside` is above 0. None of these is a failure by itself, and none is ignored.

The test has a limit. It counts records in the day files that the API reads, and it checks the API with queries for one source. It does not read every record back through the API. The API has no count, and the generators give no identity for each record.

## 5. How this differs from the real VM

- The run records its host and Docker runtime in `run.txt`. On an arm64 host such as Apple silicon, memory use is expected to carry over to x86_64, but CPU speed does not. One eighth of a fast core is not one eighth of a vCPU on a small cloud VM.
- The generators and the collector run outside the tinyobserve limit. On the real VM, tinyobserve, the collector and the operating system share the 1 GB.
- Docker can run in a Linux VM on the host, with its own page cache behavior and its own kernel.
- Other workloads on the machine compete for CPU. tinyobserve is capped at 1/8 CPU in any case.
- Only the cgroup of tinyobserve is limited and measured.
- Traffic goes over TCP in a Docker network, not over loopback.

## 6. Repeat it

You need Docker, `openssl`, and network access to pull the images (`telemetrygen`, the collector and `alpine`). Run it from any directory in the repository.

```sh
scripts/memory-proof.sh        # one hour
scripts/memory-proof.sh 180    # short dry run, 3 minutes of load
```

The script writes to `target/memory-proof/<run>/`:

| File | Content |
| --- | --- |
| `run.txt` | Date, commit, Docker versions, host details, image digests |
| `samples.csv` | One row every 10 seconds, with cgroup values and `docker stats` |
| `collector-metrics.txt` | The collector's metrics after the drain |
| `tinyobserve.log`, `collector.log` | Container logs |
| `summary.txt` | The full result, also printed at the end |

The exit code is 0 when both verdicts pass, and 1 when a verdict fails, a limit is wrong, the cgroup cannot be read, or tinyobserve stops during the run. An interrupt (Ctrl-C or SIGTERM) exits with 130 or 143.

On every exit, the script removes the containers labelled with the run, the Docker network, the volume and its temporary config directory. It keeps the `target/memory-proof/<run>/` files and the `tinyobserve:memory-proof` image.
