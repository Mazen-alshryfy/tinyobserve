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
  GEN_FAILED="$failed"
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
  LOAD_END="$(date +%s)"
  LOAD_SECS=$((LOAD_END - START))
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
  DRAIN_OK=1
  while :; do
    cur="$(sent_totals)"
    if [ "$cur" = "$prev" ] && [ "$(queue_size)" = 0 ]; then
      break
    fi
    if [ "$SECONDS" -ge "$deadline" ]; then
      echo "collector queue not drained after ${DRAIN_TIMEOUT}s" >&2
      DRAIN_OK=0
      break
    fi
    prev="$cur"
    sample_for "$SAMPLE_INTERVAL"
  done
  sample_for "$FLUSH_WAIT"
  if [ "$(sent_totals)" != "$cur" ] || [ "$(queue_size)" != 0 ]; then
    echo "collector still exporting after the flush wait" >&2
    DRAIN_OK=0
  fi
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

counter() {
  metric_sum "$1" "$(cat "$OUT/collector-metrics.txt")"
}

collect_counters() {
  SENT_LOGS="$(counter otelcol_exporter_sent_log_records)"
  SENT_METRICS="$(counter otelcol_exporter_sent_metric_points)"
  SENT_SPANS="$(counter otelcol_exporter_sent_spans)"
  FAILED_LOGS="$(counter otelcol_exporter_send_failed_log_records)"
  FAILED_METRICS="$(counter otelcol_exporter_send_failed_metric_points)"
  FAILED_SPANS="$(counter otelcol_exporter_send_failed_spans)"
}

api_post() {
  docker exec "$HELPER" curl -fsS -X POST "http://mp-tinyobserve:8080$1" \
    -H "Authorization: Bearer $API" -H 'Content-Type: application/json' -d "$2"
}

range_json() {
  printf '"start_unix_nano": "%s", "end_unix_nano": "%s"' \
    $(((START - 60) * 1000000000)) $((($(date +%s) + 60) * 1000000000))
}

# Prints "label value" per group, the last non-null value of each. Nothing when the metric is absent.
self_metric() {
  local by=""
  [ -z "$2" ] || by=", \"by\": [\"$2\"]"
  api_post /api/metrics/query "{\"name\": \"$1\", $(range_json), \"step_nanos\": \"60000000000\", \"aggregation\": \"last\", \"attributes\": {\"service.name\": \"tinyobserve\"}$by}" |
    docker exec -i "$HELPER" jq -r --arg by "$2" \
      '.groups[] | "\(.labels[$by] // "-") \(.values | map(select(. != null)) | last // 0)"'
}

collect_self_metrics() {
  REFUSED="$(self_metric tinyobserve.ingest.refused reason)"
  SET_ASIDE="$(self_metric tinyobserve.ingest.set_aside reason)"
  STORAGE_SIZE="$(self_metric tinyobserve.storage.size signal)"
  DISK_USED="$(self_metric tinyobserve.disk.used "")"
}

sum_values() {
  echo "$1" | awk '{s += $2} END {printf "%.0f", s}'
}

api_smoke() {
  local logs traces points
  logs="$(api_post /api/logs/search "{$(range_json), \"service\": \"src-01\", \"limit\": 1}" |
    docker exec -i "$HELPER" jq '.logs | length')"
  traces="$(api_post /api/traces/search "{$(range_json), \"service\": \"src-01\", \"limit\": 1}" |
    docker exec -i "$HELPER" jq '.traces | length')"
  points="$(api_post /api/metrics/query "{\"name\": \"gen\", $(range_json), \"step_nanos\": \"60000000000\", \"aggregation\": \"sum\", \"attributes\": {\"service.name\": \"src-01\"}}" |
    docker exec -i "$HELPER" jq '[.groups[].values[] | select(. != null)] | length')"
  SMOKE="logs=$logs traces=$traces metric_steps=$points"
  SMOKE_OK=0
  if [ "$logs" -ge 1 ] && [ "$traces" -ge 1 ] && [ "$points" -ge 1 ]; then SMOKE_OK=1; fi
}

final_cgroup() {
  FINAL_PEAK="$(cgroup_read memory.peak)"
  FINAL_CURRENT="$(cgroup_read memory.current)"
  FINAL_STAT="$(cgroup_read memory.stat | awk '$1 == "anon" || $1 == "file"')"
  FINAL_OOM="$(cgroup_read memory.events | awk '$1 == "oom_kill" {print $2}')"
  FINAL_CPU="$(cgroup_read cpu.stat)"
  CPU_MAX="$(cgroup_read cpu.max)"
}

stop_tinyobserve() {
  docker stop -t 30 "$TINY" >/dev/null
  STOP_EXIT="$(docker inspect -f '{{.State.ExitCode}}' "$TINY")"
  STOP_OOM="$(docker inspect -f '{{.State.OOMKilled}}' "$TINY")"
}

# Prints "signal file raw distinct series" per day file. Distinct is by stored identity.
count_stored() {
  STORED="$(docker exec "$HELPER" sh -c '
    for f in /data/logs/*.sqlite; do
      [ -e "$f" ] || continue
      echo "logs $(basename "$f") $(sqlite3 -readonly -separator " " "$f" "select (select count(*) from logs), (select count(*) from (select distinct time, body, resource_attributes from logs)), 0")"
    done
    for f in /data/traces/*.sqlite; do
      [ -e "$f" ] || continue
      echo "traces $(basename "$f") $(sqlite3 -readonly -separator " " "$f" "select (select count(*) from spans), (select count(*) from (select distinct trace_id, span_id from spans)), 0")"
    done
    for f in /data/metrics/*.sqlite; do
      [ -e "$f" ] || continue
      echo "metrics $(basename "$f") $(sqlite3 -readonly -separator " " "$f" "select (select count(*) from points p join series s on s.id = p.series where s.name = '"'"'gen'"'"'), (select count(*) from (select distinct p.series, p.time from points p join series s on s.id = p.series where s.name = '"'"'gen'"'"')), (select count(*) from series where name = '"'"'gen'"'"')")"
    done')"
  DU_KB="$(docker exec "$HELPER" du -sk /data | awk '{print $1}')"
}

stored_sum() {
  echo "$STORED" | awk -v sig="$1" -v col="$2" '$1 == sig {s += $col} END {printf "%.0f", s}'
}

check_line() {
  CHECKS="$CHECKS$(printf '%-4s %s' "$1" "$2")
"
  [ "$1" = PASS ] || DATA_OK=0
}

# Passes when $2 records over the whole duration reach 90% of the target rate $3 per second.
rate_check() {
  local detail
  detail="$1 rate $(awk -v n="$2" -v t="$DURATION" 'BEGIN {printf "%.1f", n / t}')/s, target $3/s (at least 90%)"
  if awk -v n="$2" -v t="$DURATION" -v g="$3" 'BEGIN {exit !(n / t >= 0.9 * g)}'; then
    check_line PASS "$detail"
  else
    check_line FAIL "$detail"
  fi
}

workload_checks() {
  local series
  if [ "$DRAIN_OK" = 1 ]; then
    check_line PASS "collector drained: queue empty and counters stable after the flush wait"
  else
    check_line FAIL "collector did not drain: queue not empty or counters still moving"
  fi
  if [ -z "$GEN_FAILED" ]; then
    check_line PASS "all generators exited 0"
  else
    check_line FAIL "generators exited non-zero:$GEN_FAILED"
  fi
  rate_check logs "$SENT_LOGS" "$((SOURCES * LOG_RATE))"
  rate_check metrics "$SENT_METRICS" "$(awk -v n="$SOURCES" -v r="$METRIC_RATE" 'BEGIN {printf "%.1f", n * r}')"
  rate_check spans "$SENT_SPANS" "$(awk -v n="$SOURCES" -v r="$TRACE_RATE" 'BEGIN {printf "%.1f", n * r}')"
  series="$(echo "$STORED" | awk '$1 == "metrics" && $5 > m {m = $5} END {print m + 0}')"
  if [ "$series" -ge 9000 ] && [ "$series" -le 11000 ]; then
    check_line PASS "series named gen $series (largest day file), expected 9000 to 11000"
  else
    check_line FAIL "series named gen $series (largest day file), expected 9000 to 11000"
  fi
}

verdicts() {
  local sig sent distinct
  MEMORY_OK=0
  DATA_OK=1
  CHECKS=""
  PEAK_VS_ANON=""
  MAX_ANON="$(awk -F, 'NR > 1 && $4 > m {m = $4} END {printf "%.0f", m}' "$OUT/samples.csv")"
  if [ "$FINAL_PEAK" -le 209715200 ] && [ "$FINAL_OOM" = 0 ] && [ "$STOP_EXIT" = 0 ] && [ "$STOP_OOM" = false ]; then
    MEMORY_OK=1
  fi
  if [ "$FINAL_PEAK" -gt 209715200 ] && [ "$MAX_ANON" -le 209715200 ]; then
    PEAK_VS_ANON="page cache alone pushed memory.peak over 200 MiB, anon stayed under it"
  fi
  for sig in "logs:$SENT_LOGS" "metrics:$SENT_METRICS" "traces:$SENT_SPANS"; do
    sent="${sig#*:}"
    distinct="$(stored_sum "${sig%%:*}" 4)"
    [ "$distinct" -ge "$sent" ] || DATA_OK=0
  done
  [ "$SMOKE_OK" = 1 ] || DATA_OK=0
  workload_checks
}

mib() {
  awk -v b="$1" 'BEGIN {printf "%.1f MiB", b / 1048576}'
}

signal_row() {
  local raw distinct
  raw="$(stored_sum "$1" 3)"
  distinct="$(stored_sum "$1" 4)"
  printf '%-8s expected(sent) %-9s stored distinct %-9s raw %-9s duplicates %-7s send_failed %s\n' \
    "$1" "$2" "$distinct" "$raw" "$((raw - distinct))" "$3"
  [ "$raw" -le "$2" ] || echo "  note: $1 stored raw rows exceed collector sent, duplicates present"
}

samples_summary() {
  awk -F, -v end="$LOAD_END" '
    function mb(s,   n, u) { n = s + 0; u = s; sub(/^[0-9.]+/, "", u)
      if (u == "GiB") return n * 1024; if (u == "KiB" || u == "kB") return n / 1024; if (u == "B") return n / 1048576; return n }
    NR > 1 {
      if ($2 > mc) mc = $2; if ($4 > ma) ma = $4; if ($5 > mf) mf = $5
      la = $4; lf = $5
      split($11, a, " "); if (mb(a[1]) > mt) mt = mb(a[1])
      split($13, b, " "); if (mb(b[1]) > mk) mk = mb(b[1])
      if ($12 + 0 > ct) ct = $12 + 0
      if (!seen) { seen = 1; u0 = $6; e0 = $1 }
      if ($1 <= end) { u1 = $6; e1 = $1 }
    }
    END {
      printf "max memory.current %.1f MiB, max anon %.1f MiB, max file %.1f MiB\n", mc / 1048576, ma / 1048576, mf / 1048576
      printf "last anon %.1f MiB, last file %.1f MiB\n", la / 1048576, lf / 1048576
      printf "docker stats max: tinyobserve %.1f MiB, collector %.1f MiB, tinyobserve cpu peak %.1f%%\n", mt, mk, ct
      if (e1 > e0) printf "average cores over the load: %.4f\n", (u1 - u0) / 1000000 / (e1 - e0)
    }' "$OUT/samples.csv"
}

summary() {
  local nr_periods nr_throttled throttled_usec
  nr_periods="$(echo "$FINAL_CPU" | awk '$1 == "nr_periods" {print $2}')"
  nr_throttled="$(echo "$FINAL_CPU" | awk '$1 == "nr_throttled" {print $2}')"
  throttled_usec="$(echo "$FINAL_CPU" | awk '$1 == "throttled_usec" {print $2}')"
  cat "$OUT/run.txt"
  echo
  echo "== memory =="
  echo "memory.peak $(mib "$FINAL_PEAK"), memory.current at the end $(mib "$FINAL_CURRENT"), oom_kill $FINAL_OOM"
  echo "$FINAL_STAT" | awk '{printf "final %s %.1f MiB\n", $1, $2 / 1048576}'
  samples_summary
  echo "stop: exit code $STOP_EXIT, OOMKilled $STOP_OOM"
  echo "== cpu =="
  awk -v t="$nr_throttled" -v p="$nr_periods" -v u="$throttled_usec" -v m="$CPU_MAX" \
    'BEGIN {printf "cpu.max %s, throttled periods %d of %d (%.2f%%), throttled_usec %d\n", m, t, p, (p ? 100 * t / p : 0), u}'
  echo "== rates =="
  echo "$RATES"
  echo "== tinyobserve self-metrics =="
  echo "ingest.refused by reason:"
  echo "${REFUSED:-(missing, taken as 0)}"
  echo "ingest.set_aside by reason:"
  echo "${SET_ASIDE:-(missing, taken as 0)}"
  echo "storage.size by signal (bytes):"
  echo "${STORAGE_SIZE:-(missing, taken as 0)}"
  echo "disk.used (%): $(echo "${DISK_USED:-- (missing, taken as 0)}" | cut -d' ' -f2-)"
  echo "== data =="
  signal_row logs "$SENT_LOGS" "$FAILED_LOGS"
  signal_row metrics "$SENT_METRICS" "$FAILED_METRICS"
  signal_row traces "$SENT_SPANS" "$FAILED_SPANS"
  echo "series named gen per day file (expect about $((SOURCES * 500))):"
  echo "$STORED" | awk '$1 == "metrics" {print "  " $2 " " $5}'
  echo "api smoke src-01: $SMOKE"
  echo "volume footprint: ${DU_KB} KiB (du -sk /data)"
  echo "== verdict =="
  printf '%s' "$CHECKS"
  [ "$(sum_values "$REFUSED")" = 0 ] || echo "WARNING: ingest refused: $(sum_values "$REFUSED") batches"
  [ "$(sum_values "$SET_ASIDE")" = 0 ] || echo "WARNING: ingest set aside: $(sum_values "$SET_ASIDE") records"
  [ "$((FAILED_LOGS + FAILED_METRICS + FAILED_SPANS))" = 0 ] || echo "WARNING: collector send_failed is not 0"
  [ -z "$PEAK_VS_ANON" ] || echo "$PEAK_VS_ANON"
  if [ "$MEMORY_OK" = 1 ]; then echo "memory: PASS"; else echo "memory: FAIL"; fi
  if [ "$DATA_OK" = 1 ]; then echo "data: PASS"; else echo "data: FAIL"; fi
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
  RATES="$(report_rates)"
  collect_counters
  collect_self_metrics
  api_smoke
  final_cgroup
  stop_tinyobserve
  count_stored
  verdicts
  summary | tee "$OUT/summary.txt"
  [ "$MEMORY_OK" = 1 ] && [ "$DATA_OK" = 1 ]
}

main
