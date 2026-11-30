# Install tinyobserve on a Linux VM

This guide installs a release as a hardened systemd service, connects an OpenTelemetry Collector that sends logs, metrics and traces to it, and checks that logs arrive. tinyobserve speaks plain HTTP. Keep both listeners on loopback and reach the UI through an SSH tunnel.

## Prerequisites

- A Linux VM (x86_64 or aarch64) with systemd, root access, `curl` and `sha256sum`. The manual install also needs `openssl`.
- A release version, for example `v0.2.0`. Set it once in your shell:

```sh
VERSION=v0.2.0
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

The package installs `/usr/bin/tinyobserve`, the systemd unit, and the example config as `/etc/tinyobserve/config.toml` (mode 0600, in a 0700 directory). It enables and starts the service. On the first install, it replaces the two placeholder tokens in the config with two different random 64-character hex tokens, so the service starts with private tokens.

Read the tokens. The first `tokens` line is the ingest token and the second is the API token:

```sh
TOKENS="$(sudo awk -F'"' '/^tokens = /{print $2}' /etc/tinyobserve/config.toml)"
INGEST_TOKEN="$(echo "$TOKENS" | sed -n 1p)"
API_TOKEN="$(echo "$TOKENS" | sed -n 2p)"
echo "ingest: $INGEST_TOKEN"
echo "api:    $API_TOKEN"
```

Keep both values. The collector needs the ingest token, and the UI and search API need the API token. To edit the config, run `sudo $EDITOR /etc/tinyobserve/config.toml`, then `sudo systemctl restart tinyobserve`. Continue with section 3.

The unit runs under a dynamic user and stores data in `/var/lib/private/tinyobserve`, also reachable as `/var/lib/tinyobserve`. It reads the config as a credential, so the root-owned file stays unreadable to other users.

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

The unit reads `/etc/tinyobserve/config.toml` as a root-owned file.

```sh
RAW="https://raw.githubusercontent.com/jdrouet/tinyobserve/$VERSION"
curl -fsSLO "$RAW/deploy/config.example.toml"
sudo install -d -m0700 /etc/tinyobserve
sudo install -m0600 config.example.toml /etc/tinyobserve/config.toml
INGEST_TOKEN="$(openssl rand -hex 32)"
API_TOKEN="$(openssl rand -hex 32)"
sudo sed -i \
  -e "s/replace-with-ingest-token/$INGEST_TOKEN/" \
  -e "s/replace-with-api-token/$API_TOKEN/" \
  /etc/tinyobserve/config.toml
echo "ingest: $INGEST_TOKEN"
echo "api:    $API_TOKEN"
```

Keep both values. The collector needs the ingest token, and the UI and search API need the API token. The two tokens must differ, and tinyobserve refuses to start otherwise.

### Install and start the unit

```sh
curl -fsSLO "$RAW/deploy/tinyobserve.service"
sudo install -m0644 tinyobserve.service /etc/systemd/system/tinyobserve.service
sudo systemctl daemon-reload
sudo systemctl enable --now tinyobserve
```

The unit runs under a dynamic user and stores data in `/var/lib/tinyobserve` (`StateDirectory`). Its config is passed as a credential, so the root-owned file stays unreadable to other users.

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

tinyobserve stores gauges, sums and explicit-bucket histograms. It does not store exponential histograms or summaries. It sets those data points aside, stores the rest of the batch, and answers 200 with the number of rejected data points. The collector logs a partial success warning and does not retry them. tinyobserve logs `set aside N data points`. A batch that holds only such points is acknowledged even when the disk is above its cap, because nothing is written.

tinyobserve sets aside a span whose trace ID (16 bytes) or span ID (8 bytes) is missing, has the wrong length or is all zeros. It stores the rest of the batch and answers 200 with the number of rejected spans. The collector logs a partial success warning and does not retry them. tinyobserve logs `set aside N spans`. A batch that holds only such spans is acknowledged even when the disk is above its cap, because nothing is written.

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

Check the service log for storage errors:

```sh
sudo journalctl -u tinyobserve --no-pager | grep -E 'write failed|accept failed|connection failed|retention failed|retention refused|disk cap failed|refusing ingest|accepting ingest|set aside'
```

The command prints nothing when all is well.

Check that the collector exports without failures. The counters for failed log records, metric points and spans must stay at 0:

```sh
curl -s http://127.0.0.1:8888/metrics | grep -E 'send_failed_(log_records|metric_points|spans)'
```

## 7. Change the config or the memory limit

Edit `/etc/tinyobserve/config.toml`, then restart:

```sh
sudo systemctl restart tinyobserve
```

The `[telemetry]` section sets how many days each signal is kept: `logs_retention_days` (7 by default), `metrics_retention_days` (30) and `traces_retention_days` (7). tinyobserve deletes whole days at startup and then every hour, once all of a day is older than the limit. Days are UTC. A value of 0 is refused at startup. If every day file of a signal is expired, for example because of a wrong clock, nothing is deleted for that signal and the log says `retention refused`. Metrics follow `metrics_retention_days` like any other signal, but there is no way to query them yet. Traces follow `traces_retention_days` and cannot be queried yet either. A day file holds the spans that started that day, so a trace that crosses midnight lives in two day files, and the older one can be deleted first.

`disk_cap_percent` (80 by default, 1 to 99) is the share of the filesystem holding `storage.data_dir` that may be used. It is measured like `df`, so it is not a limit on the bytes tinyobserve itself writes. tinyobserve checks it at startup and every 10 seconds. Above the cap, it deletes the oldest UTC day of any signal first, with that day's files for all signals, until use is back under the cap. It never deletes today's data, even for a signal whose other days are gone. If only today's data is left and the disk is still above the cap, collectors get 503 with `Retry-After: 10` and nothing is written. The collector exporter retries from its sending queue, and ingest resumes by itself once space is freed. Ingest is also refused until the first measurement succeeds. Use can pass the cap by up to 10 seconds of ingest, so leave margin.

The unit sets `MemoryMax=256M`. This value is a starting point and has not been load tested. To change it:

```sh
sudo systemctl edit tinyobserve
```

Add:

```ini
[Service]
MemoryMax=512M
```

Then run `sudo systemctl restart tinyobserve`.

## 8. Upgrade

Download a newer `.deb` as in section 1 and install it:

```sh
sudo apt install "./$DEB"
```

The upgrade keeps your config and restarts the service. dpkg asks what to do if you and the package both changed the config. Config changes in the package do not reach a config that you edited.

A config without `[telemetry]` uses the defaults, so the first start after upgrading deletes logs older than 7 days.

## 9. Remove

```sh
sudo apt remove tinyobserve
```

This stops and disables the service. It keeps the config and the data. To delete `/etc/tinyobserve` and the data as well, run `sudo apt purge tinyobserve`.

For a manual install, run `sudo systemctl disable --now tinyobserve`, then delete `/usr/bin/tinyobserve`, `/etc/systemd/system/tinyobserve.service`, `/etc/tinyobserve` and `/var/lib/private/tinyobserve`.
