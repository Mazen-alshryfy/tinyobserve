#!/usr/bin/env bash
# Proof that tinyobserve runs inside 1 GB of memory and 0.125 CPU. Usage: scripts/memory-proof.sh [seconds]
set -euo pipefail

TELEMETRYGEN=ghcr.io/open-telemetry/opentelemetry-collector-contrib/telemetrygen:v0.166.0
COLLECTOR=otel/opentelemetry-collector-contrib:0.166.0
TOOLS=alpine:3.24
IMAGE=tinyobserve:memory-proof

DURATION="${1:-3600}"
cd "$(dirname "$0")/.."

RUN="mp-$(date -u +%Y%m%dT%H%M%SZ)"
OUT="target/memory-proof/$RUN"
LABEL="tinyobserve.memory-proof=$RUN"
TINY="$RUN-tinyobserve"
COLL="$RUN-collector"
HELPER="$RUN-helper"
TMP=""
CGROUP=""
INGEST=""
API=""

for tool in docker openssl; do
  command -v "$tool" >/dev/null || { echo "missing prerequisite: $tool" >&2; exit 1; }
done

cleanup() {
  trap - EXIT INT TERM
  set +e
  docker ps -aq --filter "label=$LABEL" | xargs docker rm -f -v >/dev/null 2>&1
  docker network rm "$RUN" >/dev/null 2>&1
  docker volume rm "$RUN-data" >/dev/null 2>&1
  [ -n "$TMP" ] && rm -rf "$TMP"
  return 0
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

build() {
  docker build -t "$IMAGE" .
}

write_config() {
  INGEST="$(openssl rand -hex 32)"
  API="$(openssl rand -hex 32)"
  sed -e "s/replace-with-ingest-token/$INGEST/" -e "s/replace-with-api-token/$API/" \
    deploy/config.container.toml > "$TMP/config.toml"
  chmod 0644 "$TMP/config.toml"
}

write_collector_config() {
  # In-memory queue: the proof must not depend on a disk-backed queue.
  cat > "$TMP/collector.yaml" <<YAML
receivers:
  otlp:
    protocols:
      grpc:
        endpoint: 0.0.0.0:4317

processors:
  batch:
    send_batch_size: 1024
    send_batch_max_size: 2048

exporters:
  otlphttp:
    endpoint: http://mp-tinyobserve:4318
    encoding: proto
    headers:
      Authorization: "Bearer $INGEST"
    sending_queue:
      enabled: true
    retry_on_failure:
      enabled: true

service:
  telemetry:
    metrics:
      readers:
        - pull:
            exporter:
              prometheus:
                host: 0.0.0.0
                port: 8888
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
YAML
  chmod 0644 "$TMP/collector.yaml"
}

start_tinyobserve() {
  docker run -d --name "$TINY" --network "$RUN" --network-alias mp-tinyobserve \
    --label "$LABEL" --memory=1g --memory-swap=1g --cpus=0.125 \
    -v "$TMP/config.toml:/etc/tinyobserve/config.toml:ro" \
    -v "$RUN-data:/var/lib/tinyobserve" "$IMAGE" >/dev/null
}

start_collector() {
  docker run -d --name "$COLL" --network "$RUN" --network-alias mp-collector \
    --label "$LABEL" \
    -v "$TMP/collector.yaml:/etc/otelcol-contrib/config.yaml:ro" "$COLLECTOR" >/dev/null
}

start_helper() {
  docker run -d --name "$HELPER" --pid=host --cgroupns=host --network "$RUN" \
    --label "$LABEL" -v "$RUN-data:/data" "$TOOLS" sleep infinity >/dev/null
  docker exec "$HELPER" apk add --no-cache curl jq sqlite >/dev/null
}

resolve_cgroup() {
  local pid id line dir
  pid="$(docker inspect -f '{{.State.Pid}}' "$TINY")"
  id="$(docker inspect -f '{{.Id}}' "$TINY")"
  line="$(docker exec "$HELPER" sed -n 's/^0:://p' "/proc/$pid/cgroup" 2>/dev/null || true)"
  for dir in "/sys/fs/cgroup$line" "/sys/fs/cgroup/docker/$id" "/sys/fs/cgroup/system.slice/docker-$id.scope"; do
    if [ "$dir" != /sys/fs/cgroup ] && docker exec "$HELPER" test -r "$dir/memory.current"; then
      CGROUP="$dir"
      return 0
    fi
  done
  echo "preflight: cannot find the cgroup of $TINY (cgroup v2 required, pid $pid, path '$line')" >&2
  exit 1
}

cgroup_read() {
  docker exec "$HELPER" cat "$CGROUP/$1"
}

preflight_cgroup() {
  local f
  for f in memory.current memory.peak memory.stat memory.events cpu.stat; do
    cgroup_read "$f" >/dev/null 2>&1 || { echo "preflight: cannot read $CGROUP/$f" >&2; exit 1; }
  done
}

assert_limits() {
  local want got
  for want in "memory.max=1073741824" "memory.swap.max=0" "cpu.max=12500 100000"; do
    got="$(cgroup_read "${want%%=*}")"
    [ "$got" = "${want#*=}" ] || { echo "limit mismatch: ${want%%=*} is '$got', want '${want#*=}'" >&2; exit 1; }
  done
  echo "limits OK"
}

wait_ready() {
  docker exec "$HELPER" curl -fsS -o /dev/null --retry 60 --retry-delay 1 --retry-connrefused \
    http://mp-tinyobserve:8080/
}

write_run_info() {
  local img
  mkdir -p "$OUT"
  {
    echo "run: $RUN"
    echo "date: $(date -u +%Y-%m-%dT%H:%M:%SZ)"
    echo "commit: $(git rev-parse HEAD)"
    echo "duration_seconds: $DURATION"
    echo "cgroup: $CGROUP"
    docker version
    docker info --format 'OperatingSystem: {{.OperatingSystem}}
KernelVersion: {{.KernelVersion}}
Architecture: {{.Architecture}}
NCPU: {{.NCPU}}
MemTotal: {{.MemTotal}}
CgroupVersion: {{.CgroupVersion}}
CgroupDriver: {{.CgroupDriver}}'
    for img in "$IMAGE" "$TELEMETRYGEN" "$COLLECTOR" "$TOOLS"; do
      echo "image: $img"
      docker image inspect -f '  id: {{.Id}}
  repo_digests: {{.RepoDigests}}' "$img"
    done
  } > "$OUT/run.txt"
}

main() {
  TMP="$(mktemp -d)"
  build
  write_config
  write_collector_config
  docker network create --label "$LABEL" "$RUN" >/dev/null
  docker volume create --label "$LABEL" "$RUN-data" >/dev/null
  start_tinyobserve
  start_collector
  start_helper
  resolve_cgroup
  preflight_cgroup
  assert_limits
  wait_ready
  docker pull -q "$TELEMETRYGEN" >/dev/null
  write_run_info
  echo "run $RUN ready, results in $OUT (no load yet)"
}

main
