# tinyobserve

tinyobserve is a small observability backend. It receives logs, metrics and traces from an OpenTelemetry Collector over OTLP/HTTP, stores them on local disk, and lets you query them in a web UI and through an HTTP API. Monitors watch your data and send alerts through ntfy or webhook Connectors. Dashboards are defined in the config file or in their own files in a `dashboards` directory, and shown in the UI. An MCP client can search the logs at `/mcp` with the API token, see [Connect an MCP client](docs/install.md#connect-an-mcp-client).

It is made for a small machine: a 1 GB VM or a Raspberry Pi. In the one-hour test in [docs/memory-budget.md](docs/memory-budget.md), it stayed within a 200 MiB memory budget under a steady load.

![The tinyobserve web UI](docs/screenshot.png)

## What it does not do

- It has no TLS. It speaks plain HTTP, so keep both listeners on loopback and reach the UI through an SSH tunnel.
- There is no 32-bit build. It runs on 64-bit Linux (amd64 or arm64).
- Monitors, Connectors and Dashboards come from the config file, and Dashboards can also come from files in a `dashboards` directory next to it. You do not create them in the UI.
- It accepts OTLP/HTTP with protobuf only, not gRPC or JSON. It stores gauges, sums and explicit-bucket histograms, not exponential histograms or summaries.

## Quick start

You need Docker with Compose v2 and `openssl`. Pick a release, then download the Compose file and the container config, and replace the placeholder tokens:

```sh
VERSION=v0.5.0
RAW="https://raw.githubusercontent.com/jdrouet/tinyobserve/$VERSION"
mkdir -m0700 tinyobserve && cd tinyobserve
curl -fsSL "$RAW/deploy/compose.example.yaml" -o compose.yaml
curl -fsSL "$RAW/deploy/config.container.toml" -o config.toml
INGEST_TOKEN="$(openssl rand -hex 32)"
API_TOKEN="$(openssl rand -hex 32)"
sed -i.bak \
  -e "s/replace-with-ingest-token/$INGEST_TOKEN/" \
  -e "s/replace-with-api-token/$API_TOKEN/" \
  config.toml && rm config.toml.bak
chmod 0644 config.toml
echo "TINYOBSERVE_IMAGE=ghcr.io/jdrouet/tinyobserve:${VERSION#v}" > .env
docker compose up -d
```

Check that it listens, and that it refuses a request without a token (expected status 401):

```sh
docker compose logs
curl -s -o /dev/null -w '%{http_code}\n' -X POST http://127.0.0.1:4318/v1/logs
```

Send one empty but valid OTLP log record with the ingest token (expected status 200):

```sh
printf '\x0a\x04\x12\x02\x12\x00' > rec.bin
curl -s -o /dev/null -w '%{http_code}\n' \
  -H "Authorization: Bearer $INGEST_TOKEN" \
  -H 'Content-Type: application/x-protobuf' \
  --data-binary @rec.bin http://127.0.0.1:4318/v1/logs
```

Open `http://127.0.0.1:8080/` and sign in with the API token. Print it with `echo "$API_TOKEN"`. The Logs page shows the record you just sent. On a remote host, open a tunnel from your workstation first, then browse the same address:

```sh
ssh -N -L 8080:127.0.0.1:8080 user@vm
```

To send real data, point an OpenTelemetry Collector at `http://127.0.0.1:4318` with the ingest token. [docs/install.md](docs/install.md) has the collector config. Run `docker compose down -v` to remove the container and its data.

On Debian, Ubuntu or Raspberry Pi OS, you can install the `.deb` package with systemd instead. See section 1 of [docs/install.md](docs/install.md).

## More

[docs/install.md](docs/install.md) covers the config, the query API, the collector setup, Monitors, Connectors, Dashboards, upgrades and operations. [CONTEXT.md](CONTEXT.md) defines the terms, and [docs/adr](docs/adr) records the design decisions.

## License

MIT. See [LICENSE](LICENSE).
