#!/usr/bin/env bash
# Proof that tinyobserve runs inside 1 GB of memory and 0.125 CPU. Usage: scripts/memory-proof.sh [seconds]
set -euo pipefail

TELEMETRYGEN=ghcr.io/open-telemetry/opentelemetry-collector-contrib/telemetrygen:v0.166.0
COLLECTOR=otel/opentelemetry-collector-contrib:0.166.0
TOOLS=alpine:3.24
IMAGE=tinyobserve:memory-proof

SOURCES=20
LOG_RATE=5
METRIC_RATE=8.3333
TRACE_RATE=2.5
SERIES_WINDOW=60s
SAMPLE_INTERVAL=10
DRAIN_TIMEOUT=600
FLUSH_WAIT=70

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

start_generator() {
  local signal="$1" n="$2"
  shift 2
  docker run -d --name "$(printf '%s-%s-%02d' "$RUN" "$signal" "$n")" --network "$RUN" \
    --label "$LABEL" "$TELEMETRYGEN" "$signal" --otlp-endpoint mp-collector:4317 --otlp-insecure \
    --service "$(printf 'src-%02d' "$n")" --duration "${DURATION}s" --allow-export-failures \
    "$@" >/dev/null
}

run_load() {
  local n=1
  START="$(date +%s)"
  while [ "$n" -le "$SOURCES" ]; do
    start_generator logs "$n" --rate "$LOG_RATE"
    start_generator metrics "$n" --rate "$METRIC_RATE" --unique-timeseries \
      --unique-timeseries-duration "$SERIES_WINDOW"
    start_generator traces "$n" --rate "$TRACE_RATE"
    n=$((n + 1))
  done
}

generators_running() {
  [ -n "$(docker ps -q --filter "name=$RUN-(logs|metrics|traces)-")" ]
}

warn_failed_generators() {
  local failed="" name code
  for name in $(docker ps -a --format '{{.Names}}' --filter "name=$RUN-(logs|metrics|traces)-"); do
    code="$(docker inspect -f '{{.State.ExitCode}}' "$name")"
    [ "$code" = 0 ] || failed="$failed $name($code)"
  done
  [ -z "$failed" ] || echo "warning: generators exited non-zero:$failed" >&2
}

save_logs() {
  mkdir -p "$OUT"
  docker logs "$TINY" > "$OUT/tinyobserve.log" 2>&1 || true
  docker logs "$COLL" > "$OUT/collector.log" 2>&1 || true
}

abort_if_stopped() {
  [ "$(docker inspect -f '{{.State.Running}}' "$TINY")" = true ] && return 0
  echo "tinyobserve is not running: OOMKilled=$(docker inspect -f '{{.State.OOMKilled}}' "$TINY") ExitCode=$(docker inspect -f '{{.State.ExitCode}}' "$TINY")" >&2
  save_logs
  exit 1
}

stats_of() {
  docker stats --no-stream --format '{{.MemUsage}},{{.CPUPerc}}' "$1"
}

sample() {
  local stat cpu oom began=$SECONDS left
  abort_if_stopped
  stat="$(cgroup_read memory.stat | awk '$1 == "anon" {a = $2} $1 == "file" {f = $2} END {print a "," f}')"
  cpu="$(cgroup_read cpu.stat | awk '$1 == "usage_usec" {u = $2} $1 == "nr_periods" {p = $2} $1 == "nr_throttled" {t = $2} $1 == "throttled_usec" {tu = $2} END {print u "," p "," t "," tu}')"
  oom="$(cgroup_read memory.events | awk '$1 == "oom_kill" {print $2}')"
  echo "$(date +%s),$(cgroup_read memory.current),$(cgroup_read memory.peak),$stat,$cpu,$oom,$(stats_of "$TINY"),$(stats_of "$COLL")" >> "$OUT/samples.csv"
  left=$((SAMPLE_INTERVAL - (SECONDS - began)))
  [ "$left" -le 0 ] || sleep "$left"
}

sample_for() {
  local end=$((SECONDS + $1))
  while [ "$SECONDS" -lt "$end" ]; do
    sample
  done
}

sample_load() {
  echo "epoch,memory_current,memory_peak,anon,file,usage_usec,nr_periods,nr_throttled,throttled_usec,oom_kill,tinyobserve_mem,tinyobserve_cpu,collector_mem,collector_cpu" > "$OUT/samples.csv"
  while generators_running; do
    sample
  done
  LOAD_SECS=$(($(date +%s) - START))
}

collector_metrics() {
  docker exec "$HELPER" curl -fsS http://mp-collector:8888/metrics
}

metric_sum() {
  echo "$2" | awk -v re="^$1" '$0 ~ re {s += $NF} END {printf "%.0f", s}'
}

sent_totals() {
  local m
  m="$(collector_metrics)"
  echo "$(metric_sum otelcol_exporter_sent_log_records "$m") $(metric_sum otelcol_exporter_sent_metric_points "$m") $(metric_sum otelcol_exporter_sent_spans "$m")"
}

queue_size() {
  metric_sum otelcol_exporter_queue_size "$(collector_metrics)"
}

drain() {
  local deadline=$((SECONDS + DRAIN_TIMEOUT)) prev="" cur
  while :; do
    cur="$(sent_totals)"
    if [ "$cur" = "$prev" ] && [ "$(queue_size)" = 0 ]; then
      break
    fi
    if [ "$SECONDS" -ge "$deadline" ]; then
      echo "warning: collector queue not drained after ${DRAIN_TIMEOUT}s" >&2
      break
    fi
    prev="$cur"
    sample_for "$SAMPLE_INTERVAL"
  done
  sample_for "$FLUSH_WAIT"
  collector_metrics > "$OUT/collector-metrics.txt"
  save_logs
}

report_rates() {
  local logs metrics spans
  read -r logs metrics spans <<< "$(sent_totals)"
  awk -v l="$logs" -v m="$metrics" -v s="$spans" -v t="$DURATION" -v w="$LOAD_SECS" -v n="$SOURCES" \
    -v lr="$LOG_RATE" -v mr="$METRIC_RATE" -v sr="$TRACE_RATE" 'BEGIN {
      printf "generators ran %ds each, load wall time %ds (staggered start)\n", t, w
      printf "logs/s    achieved %.1f target %.1f\n", l / t, n * lr
      printf "points/s  achieved %.1f target %.1f\n", m / t, n * mr
      printf "spans/s   achieved %.1f target %.1f\n", s / t, n * sr
    }'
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
  run_load
  sample_load
  warn_failed_generators
  drain
  report_rates
  echo "run $RUN done, results in $OUT"
}

main
