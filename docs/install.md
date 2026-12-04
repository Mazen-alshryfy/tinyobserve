# Install tinyobserve on a Linux VM

This guide installs a release as a hardened systemd service, connects an OpenTelemetry Collector that sends logs, metrics and traces to it, and checks that logs arrive. tinyobserve speaks plain HTTP. Keep both listeners on loopback and reach the UI through an SSH tunnel. To run it as a container instead, follow section 10.

## Prerequisites

- A Linux VM (x86_64 or aarch64) with systemd, root access, `curl` and `sha256sum`. The manual install also needs `openssl`.
- A release version, for example `v0.6.0`. Set it once in your shell:

```sh
VERSION=v0.6.0
DEB_VERSION="${VERSION#v}"
```

- An OpenTelemetry Collector (`otelcol-contrib`) on the same VM. If the collector runs elsewhere, set `ingest.listen` to an address it can reach, and expose that address only on a trusted network. tinyobserve has no TLS.

## 1. Install the package

Use this path on Debian 11 or later, Ubuntu 22.04 or later, and Raspberry Pi OS bullseye or later. The package needs systemd 247 or later. On other hosts, follow section 2.

Release packages are named `tinyobserve_<version>-1_<arch>.deb`, where `<arch>` is `amd64` or `arm64`. The release also carries `SHA256SUMS`, which covers every asset.

```sh
ARCH="$(dpkg --print-architecture)"
DEB="tinyobserve_${DEB_VERSION}-1_${ARCH}.deb"
BASE="https://github.com/jdrouet/tinyobserve/releases/download/$VERSION"
cd "$(mktemp -d)"
curl -fsSLO "$BASE/$DEB"
curl -fsSLO "$BASE/SHA256SUMS"
sha256sum -c --ignore-missing SHA256SUMS
sudo apt install "./$DEB"
```

`sha256sum` must print `<package>: OK`. Stop if it does not.

The package installs `/usr/bin/tinyobserve`, the systemd unit, and the example config as `/etc/tinyobserve/config.toml`. It creates the `tinyobserve` system user, makes the config `root:tinyobserve` mode 0640 in a `root:tinyobserve` 0750 directory, and creates `/etc/tinyobserve/dashboards` at 0750. It enables and starts the service. On the first install, it replaces the two placeholder tokens in the config with two different random 64-character hex tokens, so the service starts with private tokens.

Read the tokens. The first `tokens` line is the ingest token and the second is the API token:

```sh
TOKENS="$(sudo awk -F'"' '/^tokens = /{print $2}' /etc/tinyobserve/config.toml)"
INGEST_TOKEN="$(echo "$TOKENS" | sed -n 1p)"
API_TOKEN="$(echo "$TOKENS" | sed -n 2p)"
echo "ingest: $INGEST_TOKEN"
echo "api:    $API_TOKEN"
```

Keep both values. The collector needs the ingest token, and the UI and query API need the API token. To edit the config, run `sudo $EDITOR /etc/tinyobserve/config.toml`, then `sudo systemctl restart tinyobserve`. Continue with section 3.

The unit runs as the `tinyobserve` user and stores data in `/var/lib/tinyobserve`. The service reads `/etc/tinyobserve/config.toml` directly and can only read it, because root owns the file.

## 2. Other Linux hosts: manual install

Use this path when no package fits your host. Skip it after section 1.

### Install the binary

Release assets are named `tinyobserve-<arch>-unknown-linux-musl`, where `<arch>` is the output of `uname -m`. The release also carries `SHA256SUMS`.

```sh
ASSET="tinyobserve-$(uname -m)-unknown-linux-musl"
BASE="https://github.com/jdrouet/tinyobserve/releases/download/$VERSION"
cd "$(mktemp -d)"
curl -fsSLO "$BASE/$ASSET"
curl -fsSLO "$BASE/SHA256SUMS"
sha256sum -c --ignore-missing SHA256SUMS
sudo install -m0755 "$ASSET" /usr/bin/tinyobserve
```

`sha256sum` must print `<asset>: OK`. Stop if it does not.

### Write the config

The unit runs as the `tinyobserve` user and reads `/etc/tinyobserve/config.toml`, a file that root owns.

```sh
sudo useradd --system --user-group --home-dir /var/lib/tinyobserve --no-create-home \
  --shell /usr/sbin/nologin --comment tinyobserve tinyobserve
RAW="https://raw.githubusercontent.com/jdrouet/tinyobserve/$VERSION"
curl -fsSLO "$RAW/deploy/config.example.toml"
sudo install -d -o root -g tinyobserve -m0750 /etc/tinyobserve
sudo install -o root -g tinyobserve -m0640 config.example.toml /etc/tinyobserve/config.toml
INGEST_TOKEN="$(openssl rand -hex 32)"
API_TOKEN="$(openssl rand -hex 32)"
sudo sed -i \
  -e "s/replace-with-ingest-token/$INGEST_TOKEN/" \
  -e "s/replace-with-api-token/$API_TOKEN/" \
  /etc/tinyobserve/config.toml
echo "ingest: $INGEST_TOKEN"
echo "api:    $API_TOKEN"
```

Keep both values. The collector needs the ingest token, and the UI and query API need the API token. The two tokens must differ, and tinyobserve refuses to start otherwise. It also refuses to start while a token still has its example value.

### Install and start the unit

```sh
curl -fsSLO "$RAW/deploy/tinyobserve.service"
sudo install -m0644 tinyobserve.service /etc/systemd/system/tinyobserve.service
sudo systemctl daemon-reload
sudo systemctl enable --now tinyobserve
```

The unit runs as the `tinyobserve` user and stores data in `/var/lib/tinyobserve` (`StateDirectory`). The service reads `/etc/tinyobserve/config.toml` directly and can only read it, because root owns the file.

## 3. Verify

```sh
systemctl status tinyobserve
sudo journalctl -u tinyobserve --no-pager | grep listening
```

The journal shows `listening on 127.0.0.1:4318` and `api listening on 127.0.0.1:8080`.

Send a request without a token. The expected status is 401:

```sh
curl -s -o /dev/null -w '%{http_code}\n' -X POST http://127.0.0.1:4318/v1/logs
```

Send one empty but valid OTLP request with the ingest token. The expected status is 200:

```sh
printf '\x0a\x04\x12\x02\x12\x00' > rec.bin
curl -s -o /dev/null -w '%{http_code}\n' \
  -H "Authorization: Bearer $INGEST_TOKEN" \
  -H 'Content-Type: application/x-protobuf' \
  --data-binary @rec.bin http://127.0.0.1:4318/v1/logs
```

This stores one empty record with the time it was received, so the search in section 6 returns it if you run that search within the hour.

Check the restart policy. Kill the process and wait about 5 seconds:

```sh
sudo systemctl kill -s KILL tinyobserve
sleep 6
systemctl is-active tinyobserve
```

The output is `active`. Reboot the VM once and run `systemctl is-active tinyobserve` again. The service must come back without a manual step.

tinyobserve also exits with status 1 when its storage writer stops (after a crash or after 6 failed writes in a row) or when its storage reader stops. The same policy restarts it after 5 seconds. The log shows `storage writer stopped` or `storage reader stopped`.

A Batch gets 200 only after its data is committed. When a write fails or the writer queue is full, the collector gets 503 with `Retry-After: 1` and retries. A retry does not store again the records that are already committed, unless they carry no timestamp.

## 4. Configure the collector

Create the queue directory and make it writable by the collector user. The user name depends on how you installed the collector. `otelcol-contrib` is the name used by the distribution packages.

```sh
sudo install -d -o otelcol-contrib -g otelcol-contrib -m0750 /var/lib/otelcol-contrib/queue
```

Export the ingest token to the collector service, for example with `sudo systemctl edit otelcol-contrib`:

```ini
[Service]
Environment=TINYOBSERVE_INGEST_TOKEN=<the ingest token>
```

Use this collector config. If the collector already has receivers, keep them and list them under `service.pipelines.logs.receivers` and `service.pipelines.metrics.receivers` and `service.pipelines.traces.receivers`. The `otlp` receiver here is only an example.

```yaml
extensions:
  file_storage:
    directory: /var/lib/otelcol-contrib/queue

receivers:
  otlp:
    protocols:
      grpc:
        endpoint: 127.0.0.1:4317

processors:
  batch:
    send_batch_size: 1024
    send_batch_max_size: 2048

exporters:
  otlphttp:
    endpoint: http://127.0.0.1:4318
    encoding: proto
    headers:
      Authorization: "Bearer ${env:TINYOBSERVE_INGEST_TOKEN}"
    sending_queue:
      enabled: true
      storage: file_storage
    retry_on_failure:
      enabled: true

service:
  extensions: [file_storage]
  pipelines:
    logs:
      receivers: [otlp]
      processors: [batch]
      exporters: [otlphttp]
    metrics:
      receivers: [otlp]
      processors: [batch]
      exporters: [otlphttp]
    traces:
      receivers: [otlp]
      processors: [batch]
      exporters: [otlphttp]
```

The metrics and traces pipelines use the same receivers, processors and exporter as the logs pipeline. The exporter appends `/v1/logs`, `/v1/metrics` and `/v1/traces` to the endpoint. tinyobserve accepts only `application/x-protobuf` with a bearer token, so `encoding: proto` is required.

tinyobserve answers 413 in these cases:

- The request holds more than 50,000 records or data points, or more than 25,000 spans.
- The body is over 4 MiB, or over 8 MiB once decoded.
- The records, once expanded in memory, exceed a 16 MiB budget. Each record counts the resource and scope data it shares with its batch, each data point counts its resource, name and unit, and each span counts its resource and scope data, so this can happen below 8 MiB decoded when large resource attributes repeat across many records, data points or spans.
- The request holds more than 200,000 nested protobuf messages (resources, groups of records, records, attributes and their values, including array and key-value list values).

The collector does not retry a batch rejected with 413, so those logs are lost. Keep `send_batch_max_size` modest to stay under these limits. At 2048 records, a batch stays under the 8 MiB decoded limit while records average under 4 KiB. Lower the value if your records are larger, or carry large resource attributes or many attributes.

tinyobserve stores gauges, sums, explicit-bucket histograms and summaries. It does not store exponential histograms. It sets those data points aside, stores the rest of the batch, and answers 200 with the number of rejected data points. The collector logs a partial success warning and does not retry them. tinyobserve logs one line starting with `set aside N data points` for each such metric, naming its type, name and service, at most once per metric per minute. It truncates names to 128 bytes and escapes them. The `tinyobserve.ingest.set_aside` self-metric still counts every point.

tinyobserve sets aside a span whose trace ID (16 bytes) or span ID (8 bytes) is missing, has the wrong length or is all zeros. It stores the rest of the batch and answers 200 with the number of rejected spans. The collector logs a partial success warning and does not retry them. tinyobserve logs `set aside N spans`.

tinyobserve also sets aside a log record, point or span whose timestamp is older than the retention of its signal or more than 1 hour after the time tinyobserve received it. A timestamp above the signed 64-bit range counts too, and so does an observed time or a point start time or span end time that large. It stores the rest of the batch and answers 200 with the number of rejected records, so the collector does not retry them. The reply message names each reason with its count. tinyobserve logs `set aside N log records` (or `data points`, `spans`) with the reason, at most once per signal per minute. The `out_of_window` self-metric counts every record. A server clock that is badly wrong sets aside good records, which shows in that self-metric.

tinyobserve stores each span with its attributes, events, links and status. It does not store the counts of dropped attributes, events and links, the schema URLs, or the scope attributes.

Restart the collector and confirm it runs:

```sh
sudo systemctl restart otelcol-contrib
systemctl is-active otelcol-contrib
```

## 5. Open the UI through an SSH tunnel

From your workstation:

```sh
ssh -N -L 8080:127.0.0.1:8080 user@vm
```

Browse `http://127.0.0.1:8080/` and sign in with the API token.

### Connect an MCP client

Any MCP client that supports streamable HTTP and custom headers can search logs, read traces, query metrics and see Monitors and Dashboards. With the tunnel open, point it at `http://127.0.0.1:8080/mcp` and send the API token as a header, `Authorization: Bearer <API token>`. For example:

```sh
claude mcp add --transport http tinyobserve http://127.0.0.1:8080/mcp --header "Authorization: Bearer $API_TOKEN"
```

The endpoint has eight read-only tools. Each returns the same JSON as the matching REST call, as text. The log and trace tools keep the 4 MiB cap.

- `search_logs` takes the same fields as the log search in [section 6](#6-check-timoniers-real-logs), including `cursor`.
- `search_traces` takes the fields of `POST /api/traces/search`, described in [the traces section](#check-timoniers-traces). `operation` is the span name. Pass `next_cursor` back as `cursor` for the next page.
- `get_trace` takes the `trace_id` field of `POST /api/traces/get` and returns the trace with every span.
- `list_metric_names` takes the same fields as `POST /api/metrics/names`.
- `get_metric_tags` takes the same fields as `POST /api/metrics/tags`.
- `query_metrics` takes the same fields as `POST /api/metrics/query`, described in [Check timonier's metrics](#check-timoniers-metrics).
- `list_monitors` takes no arguments and returns the same JSON as `POST /api/alerts`, the Monitors with the state of each Alert (see [Monitors and Connectors](#monitors-and-connectors)).
- `list_dashboards` takes no arguments and returns the same JSON as `POST /api/dashboards`, the Dashboards with their Panels and queries (see [Dashboards](#dashboards)). It reflects the current config, including dashboards files after a SIGHUP.

A missing or wrong token gets 401. The session cookie of the UI is not accepted. A client that sends an `Origin` header, such as a browser-based one, gets 403. The client stores the token in its own config, so protect that file.

## 6. Check timonier's real logs

Send timonier's real logs through the collector for a few minutes. Then run these checks on the VM to confirm every record is stored with its attributes.

Query the search API with the API token. The two timestamps are required, in nanoseconds since the Unix epoch. This example covers the last hour:

```sh
NOW="$(date +%s)"
curl -s -X POST http://127.0.0.1:8080/api/logs/search \
  -H "Authorization: Bearer $API_TOKEN" \
  -H 'Content-Type: application/json' \
  -d "{\"start_unix_nano\": \"$(( (NOW - 3600) * 1000000000 ))\", \"end_unix_nano\": \"$(( NOW * 1000000000 ))\", \"limit\": 5}"
```

The response is JSON with `logs` and `next_cursor`. Check that records appear and that each record has the `attributes` and `resource_attributes` you expect. Optional request fields are `service`, `min_severity` (`trace`, `debug`, `info`, `warn`, `error`, `fatal`), `attributes` (an object), `text` and `cursor`.

A response body is at most 4 MiB of JSON (`MAX_RESPONSE_BYTES`). When the matching records do not fit, the response stops early and sets `next_cursor`, so a page can hold fewer records than `limit` while `next_cursor` is not `null`. Pass the cursor back to get the rest. The only exception is a single record whose own response does not fit in 4 MiB: it is returned alone in its response. JSON escaping can make one stored byte up to 6 bytes long.

Check the service log for storage errors:

```sh
sudo journalctl -u tinyobserve --no-pager | grep -E 'write failed|accept failed|connection failed|retention failed|retention refused|disk cap failed|disk cap refused|refusing ingest|accepting ingest|set aside'
```

The command prints nothing when all is well.

Check that the collector exports without failures. The counters for failed log records, metric points and spans must stay at 0:

```sh
curl -s http://127.0.0.1:8888/metrics | grep -E 'send_failed_(log_records|metric_points|spans)'
```

### Check timonier's metrics

Metrics are queried with `POST /api/metrics/query`, with the API token and a JSON body. This example shows the 95th percentile of a request duration histogram for each route over the last day, in one-hour steps:

```sh
NOW="$(date +%s)"
STEP=3600
END=$(( NOW / STEP * STEP ))
START=$(( END - 86400 ))
curl -s -X POST http://127.0.0.1:8080/api/metrics/query \
  -H "Authorization: Bearer $API_TOKEN" \
  -H 'Content-Type: application/json' \
  -d "{\"name\": \"http.server.request.duration\", \"start_unix_nano\": \"$(( START * 1000000000 ))\", \"end_unix_nano\": \"$(( END * 1000000000 ))\", \"step_nanos\": \"$(( STEP * 1000000000 ))\", \"aggregation\": \"p95\", \"attributes\": {\"service.name\": \"timonier\"}, \"by\": [\"http.route\"]}"
```

Replace the name with a metric that timonier exports. To list the names that were stored over the same period, run:

```sh
curl -s -X POST http://127.0.0.1:8080/api/metrics/names \
  -H "Authorization: Bearer $API_TOKEN" \
  -H 'Content-Type: application/json' \
  -d "{\"start_unix_nano\": \"$(( START * 1000000000 ))\", \"end_unix_nano\": \"$(( END * 1000000000 ))\"}"
```

The names response is `{"metrics": [{"name": "...", "kind": "...", "unit": "...", "series": 12}], "truncated": false}`. `kind` is `gauge`, `counter` (monotonic sum), `updowncounter` (non-monotonic sum), `histogram` or `summary`. The response has one entry for each distinct name, kind and unit, sorted by name, then kind, then unit, so a name stored with two kinds appears twice. It lists at most 1000 entries, and `truncated` is `true` when more exist. Entries have day file granularity: an entry is listed when a matching series is stored in any UTC day file that overlaps the range, even if no point falls inside the range. `series` is the number of distinct Series of the entry over the range, and a Series stored on several days counts once. Like the entries, it has day file granularity. The 1000 cap applies in name order before counting, so when `truncated` is `true` the entry with the most Series can be missing.

#### Request fields

| Field | Meaning |
| --- | --- |
| `name` | The metric name. Required, matched exactly. |
| `start_unix_nano`, `end_unix_nano` | The range in nanoseconds since the Unix epoch, start included and end excluded. Required. |
| `step_nanos` | The width of each step in nanoseconds. Required, at least 1. |
| `aggregation` | One of `sum`, `avg`, `min`, `max`, `last`, `rate`, `p50`, `p95` or `p99`, or `{"quantile": q}` with `q` from 0 to 1. `p50`, `p95` and `p99` are shortcuts for 0.5, 0.95 and 0.99. Required. |
| `attributes` | An object of attribute filters. A series matches when every key has that exact value in its point attributes or its resource attributes. Optional. |
| `by` | A list of attribute keys. The result has one group for each combination of values. Optional, without it the result is one group. |

The timestamps and the step accept a JSON integer or a decimal string. Use strings in tools that read JSON numbers as floating point, because nanosecond timestamps are larger than 2^53.

#### Response

```json
{
  "timestamps_unix_nano": ["1760000000000000000", "1760003600000000000"],
  "groups": [
    {"labels": {"http.route": "/health"}, "values": [0.25, null]}
  ]
}
```

`timestamps_unix_nano` holds the start of each step as a decimal string. Each group has one entry in `values` for each step, in the same order. A label comes from the point attributes, or from the resource attributes when the point has no such key, and it is `null` when neither has it. Groups appear in the order they were first found, and a group with no value in any step is left out. Labels in a group object are sorted by key.

#### How steps and values work

- Steps are aligned on `start_unix_nano`, not on the wall clock. Pick a start that is a multiple of the step, as the example does, to get hour or minute boundaries. A point belongs to the step that holds its timestamp. The last step is shorter when the range is not a multiple of the step.
- A step without any usable point is `null`. Nothing is interpolated.
- `sum`, `avg`, `min` and `max` combine every usable point of every series in the group that falls in the step. `last` takes the latest point of each series in the step and adds those values together across the series.
- Gauges and Sums are read as plain values for these five aggregations, so an UpDownCounter that goes down simply gives a lower value.
- A point is skipped, and does not count in any way, when it has the no-recorded-value flag, when its value is NaN or infinite, when a histogram is malformed (bucket counts that do not match the bounds, bounds that are not finite or not increasing), or when a series already has a point with the same timestamp or a later one. For equal timestamps the first stored point wins.
- `rate` works on Sums and summaries and gives increase per second. For a summary, the increase is the one of its count. The increase between two consecutive points of a series is counted in the step of the later point, and the sum of the increases of the group is divided by the step width in seconds. Increases are not spread over several steps, so use a step at least as long as the collection interval, or some steps are `null` and their neighbours are high. A Delta Sum counts its own value as the increase.
- For a monotonic cumulative Sum, a counter reset happens when the start time changes or the value goes down. The increase is then the new value, so a restart never gives a negative rate or a spike. A start time of 0 means unknown and never causes a reset by itself.
- A cumulative UpDownCounter (a Sum that is not monotonic) never resets on a decrease: the rate is the signed difference, so it can be negative. When its start time changes, the point only becomes the new reference and adds nothing.
- The first point of a series has no earlier point to compare with. tinyobserve looks for one in the day file that holds `start_unix_nano` and in the day file before it, so a reference can be about two days old at most. Without one, the first point in the range is the reference and adds nothing.
- Quantiles (`p50`, `p95`, `p99` or `{"quantile": q}`) work on histograms with explicit buckets only. For each series, the count added in each bucket during a step is computed from consecutive cumulative histograms, with the same reset rules as `rate` (a changed start time or a smaller bucket count is a reset, and changed bounds start a new reference). Delta histograms count as they are. The counts of all series in the group are added, and the percentile is estimated like Prometheus `histogram_quantile`: linear inside the bucket that holds the rank, starting at 0 for the first bucket when its bound is positive. A rank in the last bucket, which has no upper bound, gives the highest finite bound. Buckets without a count are skipped, so `q = 0` gives the lower bound of the first bucket that has a count and `q = 1` the upper bound of the last one that has a count. A step without any count is `null`. The `min`, `max` and `sum` of a histogram are not used.
- Quantiles also work on summaries. They return the stored quantile that equals the asked one, with no interpolation, so `p95` and `{"quantile": 0.95}` give the same value. Summary quantiles can't be merged exactly, so when several points or series fall in one step or group, the largest value is shown. A summary that lacks the asked quantile fails the query with a 400 error, for example `summary has no 0.75 quantile, it has 0.5, 0.99`, and a Monitor on it then fails at every evaluation. A non-finite quantile value is skipped. The quantile is read as a 64-bit float, so write a summary quantile in its usual short decimal form, such as 0.75. A value typed with 16 or more significant digits may round to a different number. A `quantile` outside 0 to 1 is a 400 error, `quantile must be from 0 to 1`, and over MCP an `isError` tool result with the same text.
- `avg` on a summary is the increase of its sum divided by the increase of its count in the step, like Prometheus `rate(_sum) / rate(_count)`. It needs an earlier point, like `rate`. A step with no new observation is `null`, and a point whose sum is NaN or infinite is left out. `rate` on a summary uses the count, with the same reset rules as a monotonic cumulative Sum (a changed start time or a smaller count). A count that has not changed gives 0. Other aggregations on a summary are refused.
- Mixing is checked when series are found. `rate` needs Sums or summaries, quantiles need histograms or summaries, and the other aggregations refuse histograms. A mismatch is a 400 error, for example `rate needs a sum metric or a summary`, `quantiles need a histogram metric or a summary`, `histograms support only quantiles` or `summaries support only quantiles, avg and rate`. A query whose series mix summaries with other kinds is a 400 error too: `metric mixes summaries with other kinds, add filters`.

#### Limits and errors

A request that breaks a limit gets a 400 response with a message in `error`:

| Limit | Message |
| --- | --- |
| Range longer than 31 days | `range must not exceed 31 days` |
| More than 1000 steps | `too many steps, use a larger step` |
| More than 100 groups | `query produces too many groups, add filters or fewer by labels` |
| More than 10000 matching series | `query matches too many series, add filters` |
| More than about 16 MiB of working memory | `query needs too much memory, narrow the range or the filters` |
| More than 2,000,000 points read | `query reads too many points, narrow the range or the filters` |

A query that runs longer than `api.search_timeout_secs` gets a 503 response with `Retry-After: 1`, and the same happens when too many requests are already running. A request gets a 503 response with `Retry-After: 1` when it cannot be queued for the storage reader, because the queue is full or the reader is gone. A read that fails, or a reader that stops after it accepted the request, gets a 500 response.

#### Tags of a metric

To list the tag keys of one metric and their most common values over the same period, run:

```sh
curl -s -X POST http://127.0.0.1:8080/api/metrics/tags \
  -H "Authorization: Bearer $API_TOKEN" \
  -H 'Content-Type: application/json' \
  -d "{\"name\": \"http.server.request.duration\", \"start_unix_nano\": \"$(( START * 1000000000 ))\", \"end_unix_nano\": \"$(( END * 1000000000 ))\"}"
```

```json
{
  "series": 3,
  "tags": [
    {
      "key": "http.route",
      "kind": "point",
      "value_count": 3,
      "values": [
        {"value": "/health", "series": 1},
        {"value": "/orders", "series": 1},
        {"value": "/users", "series": 1}
      ]
    },
    {
      "key": "service.name",
      "kind": "resource",
      "value_count": 1,
      "values": [{"value": "timonier", "series": 3}]
    }
  ]
}
```

`series` counts each distinct Series once, even when it is stored in several day files. `kind` is `resource` or `point`, and a key present as both is listed twice. `value_count` is the full number of distinct values, and `values` holds at most 20 of them, the ones carried by the most Series first. Tags are sorted by `value_count`, largest first, then by key. Like the names, the result has day file granularity: a Series is counted when it is stored in any UTC day file that overlaps the range. Values use the same JSON rendering as the labels of a group. A metric with too many Series or distinct values gets a 400 response with `metric has too many series or tag values to list over this range, pick a shorter range`, at about 16 MiB of working memory. An empty name and a bad range are refused as for `/api/metrics/query`.

### Check timonier's traces

Traces are found with `POST /api/traces/search` and read whole with `POST /api/traces/get`. Both take the API token and a JSON body. This example lists the traces of the last hour that have a `GET /cart` span of at least 500 ms from the `timonier` service.

```sh
NOW="$(date +%s)"
curl -s -X POST http://127.0.0.1:8080/api/traces/search \
  -H "Authorization: Bearer $API_TOKEN" \
  -H 'Content-Type: application/json' \
  -d "{\"start_unix_nano\": \"$(( (NOW - 3600) * 1000000000 ))\", \"end_unix_nano\": \"$(( NOW * 1000000000 ))\", \"service\": \"timonier\", \"operation\": \"GET /cart\", \"min_duration_nanos\": \"500000000\"}"
```

To read one trace with all its spans, pass a `trace_id` from the search response:

```sh
curl -s -X POST http://127.0.0.1:8080/api/traces/get \
  -H "Authorization: Bearer $API_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"trace_id": "0123456789abcdef0123456789abcdef"}'
```

#### Request fields

Search:

| Field | Meaning |
| --- | --- |
| `start_unix_nano`, `end_unix_nano` | The range in nanoseconds since the Unix epoch, start included and end excluded. Required. |
| `service` | The `service.name` resource attribute of the span, matched exactly. It must be a string. Optional. |
| `operation` | The span name, matched exactly. Optional. |
| `min_duration_nanos` | The least duration of the span, in nanoseconds. Optional. |
| `attributes` | An object of attribute filters. A span matches when every key has that exact value in its own span attributes. Resource attributes are not matched. Values are typed, so `500` and `"500"` differ. Optional. |
| `errors_only` | When `true`, the trace must have a span with status code 2 (error). Optional, `false` by default. |
| `limit` | The most traces to return. Optional, 20 by default, at most 100. |
| `cursor` | The `next_cursor` of the previous page. Optional. |

Get:

| Field | Meaning |
| --- | --- |
| `trace_id` | The trace ID as 32 hex characters. Upper and lower case are accepted. Required. |

The timestamps and `min_duration_nanos` accept a JSON integer or a decimal string. Use strings in tools that read JSON numbers as floating point. Fields that are not listed are refused with a 400 response.

#### Response

Search:

```json
{
  "traces": [
    {
      "trace_id": "0123456789abcdef0123456789abcdef",
      "start_unix_nano": "1760000000000000000",
      "duration_nanos": "620000000",
      "span_count": 12,
      "error": true,
      "root": {"service": "timonier", "name": "GET /cart"},
      "incomplete": false
    }
  ],
  "next_cursor": "1760000000000000000.42"
}
```

Get returns the same fields, plus `truncated` and `spans`. Each span has `trace_id`, `span_id`, `parent_span_id` (an empty string for a root), `trace_state`, `flags`, `name`, `kind`, `start_time_unix_nano`, `end_time_unix_nano`, `status_code`, `status_message`, `attributes`, `events`, `links`, `resource_attributes`, `scope_name` and `scope_version`. IDs are lowercase hex. Timestamps and durations are decimal strings. Attribute maps are objects, as in the logs response.

The summary covers the whole trace, not only the spans that match:

- `span_count` is the number of stored spans of the trace, in every retained day file.
- `start_unix_nano` is the earliest span start. `duration_nanos` is the latest span end minus that start, and 0 when the result would be negative.
- `error` is `true` when any span has status code 2.
- `root` is the span with no parent, or with a parent ID of only zero bytes. When there are several, the earliest wins. `root.service` is `null` when the root has no string `service.name`. `root` is `null` when no such span is stored.
- `incomplete` is `true` when `root` is `null`, or when a span has a parent that is not stored. Retention deletes whole days, so a trace whose spans start on different UTC days can lose its older part. A get response is also `incomplete` when it is `truncated`.

#### How search works

- A trace matches when one span in the range meets every condition you set: `service`, `operation`, `min_duration_nanos` and `attributes`. The duration is the duration of that span, not of the trace. Conditions met by different spans do not add up. Attributes are not indexed, so the `attributes` filter does not speed a search up.
- `errors_only` is separate. It needs any span of the trace with status code 2. That span can be outside the range, or in another day file.
- Traces come newest first, ordered by their newest matching span. A trace appears once per search, even when many of its spans match.
- The `next_cursor` has the form `<start_time>.<rowid>`, like the logs cursor. Pass it back unchanged to get the next page. It is `null` after the last page. A page can hold fewer traces than `limit`, or none, and still have a `next_cursor`: the page stops when it has read its share of the data, so keep following the cursor.
- A span that is stored above the cursor between two pages can hide its trace from the later page, because tinyobserve then treats the trace as already shown.
- There is no index on the span start time. Each page sorts a day file in memory, so a busy day is slower to search. Narrow the range or add filters to speed it up.
- The 10 second limit applies to each database step: the in-memory sort before the first row, an aggregate query, or fetching one row. A step that exceeds it is stopped, and the request gets a 503 response with `Retry-After: 1`. A search read is also bounded by the row and byte budget, checked after each row, so one candidate trace can overshoot it. A lookup is bounded by its cap of 10000 spans or about 2 MiB returned, and its summary reads every span of the trace by trace ID. Both stop when the request is cancelled or the API timeout answers 503.
- A search response body is at most 4 MiB of JSON (`MAX_RESPONSE_BYTES`). When the matching summaries do not fit, the response stops early and sets `next_cursor`, so a page can hold fewer traces than `limit` while `next_cursor` is not `null`. The only exception is a single summary whose own response does not fit in 4 MiB: it is returned alone, on purpose, so paging moves forward.
- Two caps apply to get. The storage read returns at most 10000 spans, or about 2 MiB of stored span data. The JSON response is at most 4 MiB. Get returns the earliest spans that fit both, possibly none. When it returns fewer spans than `span_count`, it sets `truncated` and `incomplete` to `true`. The `span_count` still holds the full count. When even the summary does not fit in 4 MiB, `root.name` and `root.service` are shortened.

#### Limits and errors

A request that breaks a limit gets a 400 response with a message in `error`:

| Limit | Message |
| --- | --- |
| Range longer than 31 days, or start not before end | `range must not exceed 31 days`, `start must be before end` |
| `limit` of 0 | `limit must be at least 1` |
| `trace_id` that is not 32 hex characters | `trace_id must be 32 hex characters` |

A trace ID with no stored span gets a 404 response with `{"error": "trace not found"}`. A request that runs longer than `api.search_timeout_secs` gets a 503 response with `Retry-After: 1`, and the same happens when too many requests are already running. A request gets a 503 response with `Retry-After: 1` when it cannot be queued for the storage reader, because the queue is full or the reader is gone. A read that fails, or a reader that stops after it accepted the request, gets a 500 response.

### Check tinyobserve's own metrics

tinyobserve counts the batches it refuses and the records it sets aside, and also records its disk use and the size of its stored data. It stores them as metrics under the service `tinyobserve`. They are queried like any other metric. This example shows the total of each reason over the last hour, in one-minute steps:

```sh
NOW="$(date +%s)"
STEP=60
END=$(( NOW / STEP * STEP ))
START=$(( END - 3600 ))
curl -s -X POST http://127.0.0.1:8080/api/metrics/query \
  -H "Authorization: Bearer $API_TOKEN" \
  -H 'Content-Type: application/json' \
  -d "{\"name\": \"tinyobserve.ingest.refused\", \"start_unix_nano\": \"$(( START * 1000000000 ))\", \"end_unix_nano\": \"$(( END * 1000000000 ))\", \"step_nanos\": \"$(( STEP * 1000000000 ))\", \"aggregation\": \"last\", \"attributes\": {\"service.name\": \"tinyobserve\"}, \"by\": [\"reason\"]}"
```

Use `"aggregation": "rate"` for a per-second value. Replace the name with `tinyobserve.ingest.set_aside` for the set-aside records.

| Metric | Unit | Kind | `reason` | Meaning |
| --- | --- | --- | --- | --- |
| `tinyobserve.ingest.set_aside` | `{record}` | `counter` (cumulative, monotonic Sum) | `unsupported_point_kind` | Exponential histogram points, which are not stored. |
| | | | `invalid_span_id` | Spans with a missing or invalid trace or span ID. |
| | | | `out_of_window` | Log records, points and spans with a timestamp older than the retention of their signal, more than 1 hour in the future, or above the signed 64-bit range. |
| `tinyobserve.ingest.refused` | `{batch}` | `counter` (cumulative, monotonic Sum) | `disk_full` | The disk is above its cap. |
| | | | `storage_unavailable` | The storage writer queue is full, or the writer has stopped. |
| | | | `write_failed` | The storage commit failed. |

Every reason is written from the first flush and reads 0 until something happens.

| Metric | Unit | Kind | Labels | Meaning |
| --- | --- | --- | --- | --- |
| `tinyobserve.disk.used` | `%` | `gauge` | none | Share of the filesystem in use, from 0 to 100. |
| `tinyobserve.storage.size` | `By` | `gauge` | `signal`: `logs`, `metrics`, `traces` | Size of the stored day files of that signal. |

This example shows the stored size of each signal over the last hour. Reuse the variables above:

```sh
curl -s -X POST http://127.0.0.1:8080/api/metrics/query \
  -H "Authorization: Bearer $API_TOKEN" \
  -H 'Content-Type: application/json' \
  -d "{\"name\": \"tinyobserve.storage.size\", \"start_unix_nano\": \"$(( START * 1000000000 ))\", \"end_unix_nano\": \"$(( END * 1000000000 ))\", \"step_nanos\": \"$(( STEP * 1000000000 ))\", \"aggregation\": \"last\", \"attributes\": {\"service.name\": \"tinyobserve\"}, \"by\": [\"signal\"]}"
```

- `tinyobserve.disk.used` is the value that `disk_cap_percent` is compared with. It is sampled every 10 seconds and written every minute.
- A gap means the measurement failed or the disk was above its cap. Nothing is written while the disk is above its cap.
- The size includes the `-wal`, `-shm` and `-journal` files and excludes `alerting.sqlite`. It is the file length, which is close to the disk use of SQLite files.

- A total counts since the process started and starts again from 0 after a restart. `rate` handles the reset, as described above.
- The first values of every metric above appear about 1 minute after the start, then one set every minute. Up to 1 minute of counts is lost when the process crashes or is killed.
- Nothing is written while the disk is above its cap. The totals catch up at the first write after space is freed.
- Every refused attempt counts, including a batch that the collector sends again. A set-aside record counts only when its batch is not refused.
- Batches refused before ingest are not counted: bad or missing token, wrong path or method, wrong content type, body too large or not decodable, read timeout, and too many requests in flight.

## 7. Change the config or the memory limit

Edit `/etc/tinyobserve/config.toml`, then restart:

```sh
sudo systemctl restart tinyobserve
```

The `[telemetry]` section sets how many days each signal is kept: `logs_retention_days` (7 by default), `metrics_retention_days` (30) and `traces_retention_days` (7). tinyobserve deletes whole days at startup and then every hour, once all of a day is older than the limit. Days are UTC. A value of 0 is refused at startup. If every day file of a signal is expired, for example because of a wrong clock, nothing is deleted for that signal and the log says `retention refused`. Metrics follow `metrics_retention_days` like any other signal. Traces follow `traces_retention_days`. A day file holds the spans that started that day, so a trace whose spans start on different UTC days is split across day files, and the older one can be deleted first. A single span that crosses midnight stays in one file.

`disk_cap_percent` (80 by default, 1 to 99) is the share of the filesystem holding `storage.data_dir` that may be used. It is measured like `df`, so it is not a limit on the bytes tinyobserve itself writes. tinyobserve checks it at startup and every 10 seconds. Above the cap, it deletes the oldest UTC day of any signal first, with that day's files for all signals, until use is back under the cap. It never deletes today's data, even for a signal whose other days are gone. It also keeps the newest stored day of all signals when that day is more than 1 day behind today, so a clock set too far ahead cannot make it delete everything: it then deletes nothing more and the log says `disk cap refused`. Right after UTC midnight it can still delete yesterday. If nothing more can be deleted and the disk is still above the cap, collectors get 503 with `Retry-After: 10` and nothing is written. The collector exporter retries from its sending queue, and ingest resumes by itself once space is freed. Ingest is also refused until the first measurement succeeds. Use can pass the cap by up to 10 seconds of ingest, so leave margin.

The unit sets `MemoryMax=256M`. This value is a starting point and has not been load tested. For memory measured in a container limited to 1 GB, see [memory-budget.md](memory-budget.md). To change it:

```sh
sudo systemctl edit tinyobserve
```

Add:

```ini
[Service]
MemoryMax=512M
```

Then run `sudo systemctl restart tinyobserve`.

### Monitors and Connectors

The `[alerting]` section declares Monitors and the Connectors that receive their alerts. A Connector is an ntfy topic or a webhook URL. tinyobserve evaluates the Monitors and records their Alerts and notifies the Connectors of each Monitor. A config without `[alerting]` is valid.

```toml
[[alerting.connectors]]
name = "phone"
server = "https://ntfy.sh"
topic = "your-topic"
token_env = "NTFY_TOKEN"

[[alerting.monitors]]
name = "high-cpu"
interval_secs = 60
for = 3
no_data = true
connectors = ["phone"]
condition = { comparison = ">", threshold = 90 }

[alerting.monitors.query]
metric = "system.cpu.utilization"
aggregation = "avg"
step_secs = 60
by = ["host"]

[alerting.monitors.query.attributes]
state = "user"
```

A log Monitor counts the log lines that match its filters. This one fires when a service logs at least one error in a Step, and keeps one Alert per service:

```toml
[[alerting.monitors]]
name = "errors"
interval_secs = 60
connectors = ["phone"]
condition = { comparison = ">=", threshold = 1 }

[alerting.monitors.query]
signal = "logs"
min_severity = "error"
by = ["service.name"]
step_secs = 60
```

A webhook Connector looks like this:

```toml
[[alerting.connectors]]
type = "webhook"
name = "home"
url = "https://homeassistant.lan/api/webhook/your-webhook-id"
token_env = "HOME_TOKEN"
```

A Connector has these keys. `type` and `name` apply to both kinds:

- `type`: optional. `ntfy`, the default, or `webhook`.
- `name`: required. Unique name that Monitors refer to.

An ntfy Connector also has:

- `server`: required. Must start with `http://` or `https://`.
- `topic`: required. Must not be empty.
- `token_env`: optional. The name of an environment variable that holds the token. The token itself never goes in the file, and a `token` key is refused.

A webhook Connector also has:

- `url`: required. Must start with `http://` or `https://`, have a host, and hold no credentials. The path and the query are kept.
- `token_env`: optional. The name of an environment variable that holds a token, sent as `Authorization: Bearer <token>`. The token itself never goes in the file.

A key of the other kind is refused, for example `url` on an ntfy Connector or `topic` on a webhook Connector. The message gives the position of the Connector and lists the keys that are allowed:

```
alerting.connectors[0] unknown field `topic`, expected one of `name`, `url`, `token_env`
```

An unknown `type` is refused the same way. A message about an invalid `url` names the setting and never repeats the URL.

A Monitor has these keys:

- `name`: required. Unique name.
- `interval_secs`: required. How often to evaluate, at least 1.
- `for`: how many consecutive evaluations must match before it fires. At least 1, 1 by default.
- `no_data`: `true` by default. When `true`, a group with no data in a Step goes to `no_data` and sends a Notification. Set it to `false` to keep the previous state instead.
- `connectors`: names of Connectors to notify. The list may be empty, and it is empty by default.
- `condition`: required. A `comparison` (`>`, `>=`, `<` or `<=`) and a finite number `threshold`, both required.
- `query.signal`: `metrics` or `logs`. Metrics by default, so a query without it is a metric query.
- `query.step_secs`: required. The width of one step, at least 1.
- `query.by`: optional labels to group by. A label must not repeat.
- `query.attributes`: optional table of attributes that a point or a log line must have. Values are strings, booleans or numbers.

A metric Monitor also has:

- `query.metric`: required. The metric name.
- `query.aggregation`: required. One of `sum`, `avg`, `min`, `max`, `last`, `rate`, `p50`, `p95` or `p99`, as in `aggregation = "p95"`, or any quantile from 0 to 1 as in `aggregation = { quantile = 0.75 }`.

A log Monitor also has these optional keys. Its value is the number of matching lines, so it has no aggregation. A log Monitor refuses `no_data`, set to `true` or `false`: the load fails with `alerting.monitors[N].no_data does not apply to log Monitors, which count 0 when no line matches: remove it`.

- `query.service`: the `service.name` resource attribute a line must have. Must not be empty.
- `query.min_severity`: the lowest severity counted. One of `trace` (1), `debug` (5), `info` (9), `warn` (13), `error` (17) or `fatal` (21). A line without a severity never matches.
- `query.text`: a case-insensitive text that the string body of a line must contain.

A key of the other signal is refused, for example `aggregation` on a log Monitor:

```
alerting.monitors[0] unknown field `aggregation`, expected one of `service`, `min_severity`, `attributes`, `text`, `by`, `step_secs`
```

An invalid `[alerting]` section stops startup. The message starts with `alerting.` and names the setting, for example `alerting.monitors[0].connectors[0] "phone" is not a configured connector`.

#### How Monitors are evaluated

A Monitor is evaluated every `interval_secs`. Each evaluation reads one Step: the last complete Step, aligned to the Unix epoch, so a 60 second Step ends on a minute boundary. The Monitor produces one Alert per group of `query.by` labels, and a Monitor without `query.by` has one Alert. An Alert is `ok`, `firing` or `no_data`.

- A group whose value matches the condition counts one evaluation. `for` counts distinct Steps, so several evaluations inside the same Step count once.
- An Alert goes from `ok` to `firing` after `for` matching Steps in a row. It goes back to `ok` at the first Step that does not match.
- A group has no data when the query succeeds and the group is missing from the Step or has no value in it. With `no_data = true`, one such Step moves the Alert to `no_data`, and `for` does not apply. When data comes back, the Alert goes to `ok`, or to `firing` if `for` is met. With `no_data = false`, the Alert keeps its state and is never forgotten.
- Only Steps that start after the Monitor was first tracked are judged for no data (the first evaluation after a start, a reload that adds the Monitor, or an edit of its query), so a restart or a new Monitor is not judged on a Step that began before it. A Monitor without `query.by` whose metric never reports goes to `no_data` at its first judged Step.
- A grouped Alert that stays in `no_data` for 7 days is forgotten without notice, and its change history is kept. If the group returns, it is a new Alert. An Alert of a Monitor without `query.by` is never forgotten.
- A failed query never means no data.
- A log Monitor never goes to `no_data`. A Step with no matching line is a count of 0, and the condition judges it. Each group already known, including those restored after a restart, is judged with 0 when it has no line, so a firing group recovers and a `<` condition can fire. A log Monitor without `query.by` always judges its one Alert. The groups are kept until the Monitor is removed or its query is edited, and never forgotten by age, so avoid a `by` label with many values.
- A log evaluation counts at most 100 groups. Beyond that it fails, and the Alerts stay unchanged: add filters or use fewer `by` labels. It reads every line of the Step that passes `min_severity`, so keep `step_secs` small and `min_severity` set on a busy service.
- A line that arrives after its Step was evaluated is not counted, so keep `step_secs` above the export interval for logs too.
- Points that arrive late can cause a false `no_data` followed by a recovery. Keep `step_secs` above the interval at which your sources export.
- Alert states are stored in `alerting.sqlite` in `storage.data_dir`. Retention and the disk cap never delete this file, so include it in your backups. The count of matching Steps is kept in memory only, so after a restart a firing Alert stays firing, and an Alert that was about to fire can fire up to `for` minus 1 Steps later.
- Removing or renaming a Monitor deletes its Alerts without notice. Changing its `query` does the same. Changing only the `condition`, `for`, `interval_secs`, `no_data` or `connectors` keeps the Alerts and restarts the count. A change of `query` made together with a restart is not detected, and the old Alerts stay.
- A failed query or store write leaves the Alert unchanged and is retried at the next interval.
- Evaluations queue behind searches, and a metric query or a log count that runs longer than 10 seconds is stopped.

Each state change is logged. The line is `alert {monitor} {group} {from} -> {to}`, for example `alert hot {"host":{"s":"a"}} ok -> firing`, or `alert hot {"host":{"s":"a"}} ok -> no_data`. The group is an encoded form of the label values and is stable but not meant for display. A failed evaluation logs `monitor {name} evaluation failed: {error}`.

#### How Notifications are sent

Each Alert change writes one Notification per Connector of the Monitor. The Notifications go in `alerting.sqlite`, in the same transaction as the Alert change, so a crash never loses one. A Monitor with no `connectors` sends nothing.

- An ntfy Connector receives an HTTP POST to its `server` and `topic`. A firing Alert has `Priority: high` and a title such as `hot firing: host=a`. An Alert that goes to `no_data` has `Priority: high` and a title such as `hot no data: host=a`. A recovery has the default priority and a title such as `hot recovered: host=a`. An Alert that leaves `no_data` sends a recovery, or a firing Notification if it goes straight to `firing`.
- A webhook Connector receives an HTTP POST to its `url` with the JSON body described in "Webhook body". Any 2xx answer counts as delivered. Any other answer, including a redirect, is a failed send.
- Every failed send is retried, including a refused request such as a bad token. The wait starts at 10 seconds, grows with the age of the Notification and stops growing at 1 hour. Notifications of one Connector are sent in order, so a Connector that is down delays its later Notifications.
- A Notification is given up at the first failed attempt at or after 24 hours from its creation. The 24 hours is a threshold, not a deadline. The give-up is logged. The Notification is kept and marked as failed, and the Alert list shows `notification_failed`. A given-up Notification is never sent again.
- Delivery is at least once. If tinyobserve stops after the Connector accepted a Notification and before it recorded that, the Notification is sent again after the restart.
- Alert changes are kept for 30 days, then deleted. Failed Notifications are kept for 30 days from the give-up, then deleted.
- The certificate of an `https` `server` or `url` is checked against the Mozilla root certificates built into tinyobserve. The system store (for example `/etc/ssl/certs`) is not read, so self-signed certificates and private CAs are not supported. A failed check is retried like any other failure, and the log names the error, for example `invalid peer certificate: UnknownIssuer`. The default `https` port is 443.
- The token is never logged, and neither is a webhook `url`. A webhook URL can hold a secret, such as a Home Assistant webhook id, so keep the config file readable only by its owner.

Each outcome is logged:

- `notification {id} to {connector} delivered: {title}`
- `notification {id} to {connector} failed, retrying: {error}`
- `notification {id} to {connector} failed for 24 hours, giving up: {error}`
- `notification dispatch failed: {error}` when the outbox cannot be read or updated.

#### Webhook body

A webhook Connector sends a POST with `Content-Type: application/json` and `Authorization: Bearer <token>` when `token_env` is set. This body is a stable public contract. A firing:

```json
{
  "monitor": "hot",
  "labels": {"host": "a"},
  "previous_state": "ok",
  "state": "firing",
  "changed_unix_nano": "1760000000000000000"
}
```

A recovery:

```json
{
  "monitor": "hot",
  "labels": {"host": "a"},
  "previous_state": "firing",
  "state": "ok",
  "changed_unix_nano": "1760000000000000000"
}
```

The body is compact JSON with the fields in this order:

- `monitor`: the name of the Monitor.
- `labels`: an object with the `query.by` labels of the Alert, sorted by key. Each value is the text of the attribute, or `null` when the point lacked it. A Monitor without `query.by` sends `{}`. A string is sent as is, an integer in decimal, a boolean as `true` or `false`, and a double in Rust's shortest form, so `1.5` stays `1.5` and `2.0` becomes `2`. Other attribute types have an unspecified text.
- `previous_state` and `state`: `ok`, `firing` or `no_data`.
- `changed_unix_nano`: the time of the change in Unix nanoseconds, as a decimal string. It is the same as `since_unix_nano` in `/api/alerts`.

Existing fields never change name, meaning or order. New fields may be added, so a consumer must ignore the fields it does not know. Only POST is used.

#### List the Alert states

`POST /api/alerts` lists every Monitor with its Alerts. It takes the API token, as a Bearer header or the UI session cookie, and a JSON content type. The body is ignored.

```sh
curl -s -X POST http://127.0.0.1:8080/api/alerts \
  -H "Authorization: Bearer $API_TOKEN" \
  -H 'Content-Type: application/json'
```

```json
{
  "monitors": [
    {
      "name": "hot",
      "alerts": [
        {
          "group": "{\"host\":{\"s\":\"a\"}}",
          "state": "firing",
          "since_unix_nano": "1760000000000000000",
          "notification_failed": false
        }
      ]
    },
    {"name": "cold", "alerts": []}
  ]
}
```

`state` is `ok`, `firing` or `no_data`. Monitors appear in config order, and the Alerts of a Monitor are sorted by `group`. A Monitor that has no Alert yet has an empty list. The Alerts of a Monitor that is no longer in the config are hidden. After a reload the list follows the new config at once, and the evaluator catches up at its next tick.

`since_unix_nano` is a decimal string, like the timestamps of the other endpoints. It is the time of the last state change, or the time the Alert was created when it started as `ok`. `notification_failed` is `true` when the latest change of the Alert has a Notification that was given up, as described in "How Notifications are sent". The ingest token and a missing token both get a 401 response.

#### Set a Connector token

Create a root-owned file that holds the token:

```sh
sudo install -m 0600 /dev/null /etc/tinyobserve/env
echo 'NTFY_TOKEN=your-token' | sudo tee /etc/tinyobserve/env > /dev/null
```

Run `sudo systemctl edit tinyobserve` and add:

```ini
[Service]
EnvironmentFile=/etc/tinyobserve/env
```

The service manager reads the file as root. A variable that `token_env` names must be set and not empty, otherwise the config is refused and the message names the variable. Environment changes need `sudo systemctl restart tinyobserve`.

#### Apply a change without a restart

Run:

```sh
sudo systemctl reload tinyobserve
```

This first checks the config and every Dashboard file as the service user, and then sends SIGHUP. tinyobserve rereads `/etc/tinyobserve/config.toml` and the dashboards directory and applies the new `[alerting]` section and the new Dashboards. If the check finds an error, `systemctl reload` exits non-zero and sends no SIGHUP, so the service keeps its Monitors, Connectors and Dashboards. `systemctl` only says that the job failed. The reason is `error: ` followed by the setting or the file, and it is in `systemctl status tinyobserve` and `journalctl -u tinyobserve`.

A file can still change between the check and the signal, and `kill -HUP` without systemd has no check. In those cases the journal has the result. The line is `config reloaded (monitors: N, connectors: M, dashboards: K)`, or `config reload failed, keeping monitors: N, connectors: M, dashboards: K: ` followed by the error. After a failure, the previous Monitors, Connectors and Dashboards stay in place.

A reload that changes a Monitor's `query` forgets that Monitor's Alerts without a Notification. Alerts that the new Query produces notify as usual. "How Monitors are evaluated" lists which changes keep the Alerts.

To check a change before you reload, run:

```sh
sudo -u tinyobserve tinyobserve --check --config /etc/tinyobserve/config.toml
```

Run it as the service user, because root can read files that the service cannot. It prints `config ok (monitors: N, connectors: M, dashboards: K)` and exits 0, or prints `error: ` followed by the reason and exits 1. If a `token_env` names a variable, set that variable for this command too, because it does not read the `Environment=` or `EnvironmentFile=` of the unit.

Every other section (`[ingest]`, `[api]`, `[storage]`, `[telemetry]`) and any change to an environment variable still needs `sudo systemctl restart tinyobserve`. After you edit an environment variable, restart instead of reloading: the reload check reads the current environment of the unit, and the running service keeps the one it started with. When you run tinyobserve without systemd, `kill -HUP <pid>` does the same reload.

### Dashboards

A Dashboard is a named list of Panels that you define in the config file or in its own file (see below). Each `[[dashboards]]` entry has a unique `name`, a `title` and a `range`, which is one of `15m`, `1h`, `6h`, `24h`, `7d` or `31d`. Each Panel has a required `kind`, an optional `title` and a `query`. The `kind` is `timeseries` (a chart), `value` (one number per Group over the whole range, with the metric's unit) or `logs` (the newest matching log lines).

A `timeseries` or `value` query has a `metric` and an `aggregation` (the values of a metric Monitor, so `aggregation = { quantile = 0.75 }` works too), and optional `by` labels and `attributes`. It has no step: the browser picks it from the time range.

A `logs` query has only optional settings: `service`, `min_severity` (one of `trace`, `debug`, `info`, `warn`, `error` or `fatal`), `text` and `attributes`. It has no `by` and no step. The Panel shows the 20 newest matching lines and links to the Logs page.

```toml
[[dashboards]]
name = "timonier"
title = "timonier overview"
range = "6h"

[dashboards.variable]
attribute = "deployment.environment"
values = ["production", "staging"]

[[dashboards.panels]]
kind = "timeseries"
title = "Latency p95"

[dashboards.panels.query]
metric = "http.server.request.duration"
aggregation = "p95"
by = ["http.route"]

[[dashboards.panels]]
kind = "value"
title = "Latency p95, whole range"

[dashboards.panels.query]
metric = "http.server.request.duration"
aggregation = "p95"

[dashboards.panels.thresholds]
warn = 0.5
critical = 1
# worse = "lower"   for a number where less is bad, like free disk

[[dashboards.panels]]
kind = "logs"
title = "timonier errors"

[dashboards.panels.query]
service = "timonier"
min_severity = "error"

[[dashboards.panels]]
kind = "value"

[dashboards.panels.query]
metric = "go_gc_duration_seconds"
aggregation = { quantile = 0.75 }
```

A Panel without a `title` is headed with its metric and aggregation, here `go_gc_duration_seconds, quantile 0.75`, and `http.server.request.duration, p95` for `p95`.

The `[dashboards.variable]` table is optional. It has one `attribute` and a non-empty list of `values`, and the first value is the default. The page shows the values in a dropdown and keeps the choice in the URL as `var`. Every Panel, and its "Open in Logs" link, gets the filter. Startup is refused for an empty attribute, empty or repeated values, and a Panel whose `query.attributes` already sets the Variable's attribute; the message names the Panel.

A `value` Panel takes the same fields as a `timeseries` Panel. Its number follows the aggregation: `rate` is the average per second over the range, and `sum` is the total.

A `value` Panel can also set `thresholds`. The keys are `warn` and `critical` (set at least one) and `worse`, which is `"higher"` (the default) or `"lower"`. The limits are in the unit of the raw query result, seconds in the example and per second for `rate`, before any `k`, `M` or `G` prefix. A value that reaches a limit counts as crossing it. The tile shows OK, Warning or Critical as text and as a coloured bar. Startup is refused, with a message that names the setting, for `thresholds` on a `timeseries` Panel, for neither limit, for a limit that is not finite, and for limits in the wrong order: `warn` must be below `critical` when higher is worse, and above it when lower is worse.

#### Dashboards in their own files

Instead of `[[dashboards]]` in the config file, you can keep each Dashboard in its own file in the `dashboards` directory next to `config.toml`. The package creates it. On a manual install, run `sudo install -d -o root -g tinyobserve -m0750 /etc/tinyobserve/dashboards`. Root owns the files, the `tinyobserve` group can read them and nobody else can change them, so create each one with `sudo install -o root -g tinyobserve -m0640 timonier.toml /etc/tinyobserve/dashboards/timonier.toml`. A file such as `/etc/tinyobserve/dashboards/timonier.toml` holds the same settings as one `[[dashboards]]` entry, at the top level:

```toml
title = "timonier overview"
range = "6h"

[variable]
attribute = "deployment.environment"
values = ["production", "staging"]

[[panels]]
kind = "timeseries"
title = "Latency p95"

[panels.query]
metric = "http.server.request.duration"
aggregation = "p95"
by = ["http.route"]
```

The name of the Dashboard is the file name without `.toml`, here `timonier`. A file has no `name` and no `[[dashboards]]` wrapper, and tinyobserve refuses either. Only files that end in `.toml` are read. Other files, files whose name starts with a dot and subdirectories are ignored. The Dashboards of `config.toml` come first, then the files in order of file name. A name used in both places is refused, and the message names both.

The service must be able to read each file, and the target of a symlink as well. If the service cannot read a file, or cannot follow a symlink, it logs `error: cannot read dashboard <path>, skipping it: <reason>` and loads the other Dashboards. `tinyobserve --check` logs the same line and still passes.

An invalid Dashboard, in the config file or in a file, stops startup, and the message names the setting, for example `dashboards[0].panels[0] unknown field` or, for a file, `panels[0] unknown field`. An invalid Dashboard in a reload keeps the previous Dashboards and logs the same message. To apply a change to a Dashboard, run `sudo systemctl reload tinyobserve`.

## 8. Upgrade

Download a newer `.deb` as in section 1 and install it:

```sh
sudo apt install "./$DEB"
```

The upgrade keeps your config and restarts the service. dpkg asks what to do if you and the package both changed the config. Config changes in the package do not reach a config that you edited.

This applies to upgrades from versions that already run as the `tinyobserve` user. Versions before that, 0.6.0 and earlier, run under a dynamic user and have no automatic upgrade.

A config without `[telemetry]` uses the defaults, so the first start after upgrading deletes logs older than 7 days.

### Upgrading from 0.6.0 or earlier

Do a clean reinstall. The stored data (metrics, logs, spans and alert state) is not carried over, because purge deletes it.

1. Back up the config and the dashboards:

   ```sh
   mkdir tinyobserve-backup
   sudo cp /etc/tinyobserve/config.toml tinyobserve-backup/
   sudo cp -r /etc/tinyobserve/dashboards tinyobserve-backup/
   ```

   The second `cp` fails if you have no `dashboards` directory. Skip it then.
2. Purge the old package: `sudo apt purge tinyobserve`.
3. Install the new `.deb` as in section 1.
4. Restore the config and the dashboards with the new owner and modes:

   ```sh
   sudo install -o root -g tinyobserve -m0640 tinyobserve-backup/config.toml /etc/tinyobserve/config.toml
   sudo install -o root -g tinyobserve -m0640 tinyobserve-backup/dashboards/*.toml /etc/tinyobserve/dashboards/
   ```

   Skip the second `install` line if you had no dashboards.

5. Run `sudo systemctl restart tinyobserve`.

For a manual install, run `sudo systemctl disable --now tinyobserve`, then delete `/etc/systemd/system/tinyobserve.service`, `/var/lib/tinyobserve` (a symlink to `private/tinyobserve`) and `/var/lib/private/tinyobserve`, for example `sudo rm -rf /var/lib/tinyobserve /var/lib/private/tinyobserve`, and follow section 2 again. Keep your config and dashboards, and restore them with the modes from section 2.

## 9. Remove

```sh
sudo apt remove tinyobserve
```

This stops and disables the service. It keeps the config and the data. To delete `/etc/tinyobserve` and the data as well, run `sudo apt purge tinyobserve`. Purge keeps the `tinyobserve` system user.

For a manual install, run `sudo systemctl disable --now tinyobserve`, then delete `/usr/bin/tinyobserve`, `/etc/systemd/system/tinyobserve.service`, `/etc/tinyobserve` and `/var/lib/tinyobserve`. To remove the system user as well, run `sudo userdel tinyobserve`.

## 10. Run as a container

Use this path to run tinyobserve with Docker Compose instead of systemd. You need Docker with Compose v2 on a 64-bit host (amd64 or arm64, so 64-bit Raspberry Pi OS). There is no 32-bit build, and sections 1 and 2 do not apply.

The image is `ghcr.io/jdrouet/tinyobserve`, with the tags `X.Y.Z` (the release version without the `v`) and `latest`. It is built for `linux/amd64` and `linux/arm64` from the same static binaries as the release. It is a scratch image of under 10 MB with no shell. It runs as uid 10001.

### Start it

Set `VERSION` as in the prerequisites. Download the Compose file and the container config, and replace the placeholder tokens as in section 2:

```sh
RAW="https://raw.githubusercontent.com/jdrouet/tinyobserve/$VERSION"
mkdir -m0700 tinyobserve && cd tinyobserve
curl -fsSL "$RAW/deploy/compose.example.yaml" -o compose.yaml
curl -fsSL "$RAW/deploy/config.container.toml" -o config.toml
INGEST_TOKEN="$(openssl rand -hex 32)"
API_TOKEN="$(openssl rand -hex 32)"
sed -i \
  -e "s/replace-with-ingest-token/$INGEST_TOKEN/" \
  -e "s/replace-with-api-token/$API_TOKEN/" \
  config.toml
chmod 0644 config.toml
echo "TINYOBSERVE_IMAGE=ghcr.io/jdrouet/tinyobserve:${VERSION#v}" > .env
docker compose up -d
```

The `.env` file pins the image to the release whose files you downloaded.

tinyobserve refuses to start while a token still has its example value or when the two tokens are equal. The container user (uid 10001) must read `config.toml`, so the file is mode 0644 and the 0700 directory keeps other host users out. To keep mode 0600 instead, run `sudo chown 10001:10001 config.toml`.

Run `docker compose logs`. It shows `listening on 0.0.0.0:4318` and `api listening on 0.0.0.0:8080`. Then run the checks of section 3 with the same variables. Without a token, the status is 401. With the ingest token and `rec.bin`, it is 200.

The Compose file publishes both ports on `127.0.0.1` only, because tinyobserve has no TLS. Inside the container it listens on `0.0.0.0`. A collector in the same Compose project reaches it at `http://tinyobserve:4318`. Sections 4 to 7 apply unchanged, including the SSH tunnel for the UI.

### Data, stop and restart

Data lives in the named volume `data`, mounted at `/var/lib/tinyobserve`. It survives `docker compose down` and image upgrades. `docker compose down -v` deletes it. For a bind mount, run `sudo chown 10001:10001` on the host directory first.

SIGTERM and SIGINT make tinyobserve exit 0 within about a second, so the default 10 second grace period is enough. Every batch that got a 200 is already committed, as described in section 3. A batch in flight at the stop gets no 200, and the collector retries it.

`restart: unless-stopped` brings the container back after an exit with status 1, which happens when the storage writer or reader stops, like `Restart=on-failure` in the systemd unit. There is no healthcheck, because the image has no shell or `curl` and tinyobserve has no health command. Use the restart policy and the checks above.

After you edit `config.toml`, run `docker compose restart`. The single-file mount does not follow an editor that replaces the file. A change to `[alerting]` also applies with `docker compose kill -s HUP tinyobserve`.

To use Dashboard files, uncomment the `./dashboards:/etc/tinyobserve/dashboards:ro` volume in `compose.yaml` and make the files readable by uid 10001, for example mode 0644. A directory mount follows edits, so `docker compose kill -s HUP tinyobserve` applies a change to a file in it.

### Upgrade

Set `VERSION` to the new release. Download `compose.yaml` again as above. Download `config.container.toml` to a new name, not over `config.toml`, because that file holds your tokens. Compare the two and copy over any change. Then update the image and restart:

```sh
echo "TINYOBSERVE_IMAGE=ghcr.io/jdrouet/tinyobserve:${VERSION#v}" > .env
docker compose pull && docker compose up -d
```

### Build the image locally

From a repository checkout:

```sh
docker build -t tinyobserve .
```

This compiles in a Rust Alpine stage and builds for the host architecture. For another architecture, run it under emulation with `docker buildx build --platform linux/amd64 --load -t tinyobserve .`. Run the Compose file with the local image:

```sh
TINYOBSERVE_IMAGE=tinyobserve docker compose up -d --pull never
```

To limit memory, add `mem_limit: 256m` to the service in Compose, or pass `--memory 256m` to `docker run`. [memory-budget.md](memory-budget.md) shows how much memory tinyobserve uses under a steady load.
