#!/usr/bin/env bash
# benchmarks/scale/run.sh: scale/load benchmark driver.
#
#   SCALES="s m" benchmarks/scale/run.sh
#
# For each scale: generate the dataset (cached under $DATA_ROOT), then for each
# backend bulk-load it from empty, run the correctness checks (the run fails on
# a wrong answer), then run every scenario REPS times. Results go to
# benchmarks/results/scale-<UTC>/ (or $OUT): raw.csv (every rep),
# timings.csv (median of reps), per-scenario logs, env.txt.
# See README.md for every knob. All knobs are env vars and all are recorded in env.txt.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(cd "$HERE/../.." && pwd)"
STAMP="$(date -u +%Y-%m-%dT%H%M%SZ)"
OUT="${OUT:-$REPO/benchmarks/results/scale-$STAMP}"
DATA_ROOT="${DATA_ROOT:-/tmp/mentat-scale-data}"   # datasets (regenerable, never committed)
WORK="${WORK:-$DATA_ROOT/work}"                    # store files
SCALES="${SCALES:-s}"
BACKENDS="${BACKENDS:-embedded}"
SCENARIOS="${SCENARIOS-point_lookup ref_traversal aggregate predicate_scan pull as_of since input_bindings}"
EXTRA="${EXTRA-write_mixed concurrency_sweep cold_vs_warm}"   # + sustained (SUSTAINED_S>0)
CLIENTS="${CLIENTS:-1 8 32 64 128}"               # concurrency_sweep points
REPS="${REPS:-3}"
MIN_S="${MIN_S:-10}"        # per point: run at least MIN_S seconds AND MIN_N samples...
MIN_N="${MIN_N:-30}"
MAX_S="${MAX_S:-60}"        # ...but stop at MAX_S (slow scenarios: fewer samples, noted in count)
PROBE_S="${PROBE_S:-20}"    # first call slower than this => op=ceiling row, scenario skipped
MIXED_S="${MIXED_S:-60}"    # write_mixed duration
MIXED_READERS="${MIXED_READERS:-8}"
SUSTAINED_S="${SUSTAINED_S:-0}"    # >0: run `sustained` on the largest scale for this long
SUSTAINED_CLIENTS="${SUSTAINED_CLIENTS:-32}"
LOAD_MAX_S="${LOAD_MAX_S:-5400}"   # per-backend bulk-load cap => ceiling record
PHASE="${PHASE:-all}"              # all | load (load+check only) | bench (reuse loaded stores) | sustained (only)
export LOAD_MAX_S

PY="${PY:-python3}"
RUNNER="${RUNNER:-$REPO/target/release/mentat-scale}"
export RUNNER

mkdir -p "$OUT/logs" "$DATA_ROOT" "$WORK"
RAW="$OUT/raw.csv"
[ -f "$RAW" ] || echo "scenario,backend,scale,n_datoms,clients,op,count,p50_ms,p95_ms,p99_ms,max_ms,throughput_ops_s,errors,rep" > "$RAW"
LOADS="$OUT/loads.csv"
[ -f "$LOADS" ] || echo "backend,scale,n_datoms,load_s,datoms_per_s,store_bytes,ceiling,note" > "$LOADS"
CHECKS="$OUT/checks.txt"
FAILED=0

log() { echo "[$(date -u +%H:%M:%S)] $*" | tee -a "$OUT/run.log" >&2; }
has() { [[ " $1 " == *" $2 "* ]]; }

# ---------------------------------------------------------------- env.txt
knobs_txt() {
  {
    echo
    echo "invocation $(date -u +%FT%TZ): PHASE=$PHASE SCALES='$SCALES' BACKENDS='$BACKENDS' cpu_affinity=$(taskset -pc $$ | sed 's/.*: //')"
    echo "  SCENARIOS='$SCENARIOS' EXTRA='$EXTRA' CLIENTS='$CLIENTS' REPS=$REPS MIN_S=$MIN_S MIN_N=$MIN_N MAX_S=$MAX_S"
    echo "  PROBE_S=$PROBE_S MIXED_S=$MIXED_S MIXED_READERS=$MIXED_READERS SUSTAINED_S=$SUSTAINED_S SUSTAINED_CLIENTS=$SUSTAINED_CLIENTS"
    echo "  LOAD_MAX_S=$LOAD_MAX_S"
    echo "  warmup=3 calls (discarded) seed=20260509"
  } >> "$OUT/env.txt"
}

env_txt() {
  [ -f "$OUT/env.txt" ] && return 0
  {
    echo "date_utc:        $(date -u +%FT%TZ)"
    echo "host:            $(hostname)"
    echo "instance_type:   $(curl -s -m 2 -H "X-aws-ec2-metadata-token: $(curl -s -m 2 -X PUT http://169.254.169.254/latest/api/token -H 'X-aws-ec2-metadata-token-ttl-seconds: 60')" http://169.254.169.254/latest/meta-data/instance-type 2>/dev/null || echo n/a)"
    echo "kernel:          $(uname -r)"
    echo "cpu_model:       $(grep -m1 'model name' /proc/cpuinfo | sed 's/^[^:]*: //')"
    echo "cpus:            $(nproc)"
    echo "sockets/numa:    $(lscpu | awk -F: '/Socket\(s\)|NUMA node\(s\)/{gsub(/ /,"",$2); printf "%s ", $2}')"
    echo "mem_total_gib:   $(awk '/MemTotal/{printf "%.1f", $2/1048576}' /proc/meminfo)"
    echo "thp:             $(cat /sys/kernel/mm/transparent_hugepage/enabled 2>/dev/null)"
    echo "governor:        $(cat /sys/devices/system/cpu/cpu0/cpufreq/scaling_governor 2>/dev/null || echo n/a)"
    echo "numa_balancing:  $(cat /proc/sys/kernel/numa_balancing 2>/dev/null)"
    echo "overcommit:      $(cat /proc/sys/vm/overcommit_memory)"
    echo "storage:";  lsblk -o NAME,SIZE,TYPE,MODEL,MOUNTPOINT | sed 's/^/  /'
    [ -e /proc/mdstat ] && { echo "mdstat:"; sed 's/^/  /' /proc/mdstat; }
    echo "data_fs:         $(df -hT "$WORK" | tail -1)"
    echo "mentat_git:      ${MENTAT_GIT:-$(git -C "$REPO" rev-parse HEAD 2>/dev/null || echo n/a)}"
    echo "rustc:           $(rustc --version 2>/dev/null || echo n/a)"
    echo "python:          $($PY --version 2>&1)"
  } > "$OUT/env.txt"
}

# ---------------------------------------------------------------- data
gen() {  # gen SCALE -> dataset dir
  local d="$DATA_ROOT/$1"
  if [ ! -f "$d/meta.json" ]; then
    log "gen $1"
    $PY "$HERE/gen.py" "$1" "$d" >&2
  fi
  echo "$d"
}
mget() { $PY -c "import json,sys; print(json.load(open('$1/meta.json'))['$2'])"; }

# A store that write_mixed or sustained has written to no longer matches
# the generator's truth for state-dependent checks: those runs leave a
# marker, and later checks of that target use --post-write.
pw() { [ -f "$WORK/mutated-$1" ] && echo --post-write; true; }
mutated() { touch "$WORK/mutated-$1"; }

sampler() {  # BACKEND SCALE: every 10s -> logs/sampler-*.log (memory, RSS, iostat)
  local be=$1 sc=$2 f="$OUT/logs/sampler-$1-$2.log"
  iostat -x -m 10 > "$OUT/logs/iostat-$be-$sc.log" 2>&1 &
  local ip=$!
  trap 'kill $ip 2>/dev/null; exit 0' TERM
  while true; do
    {
      echo "== $(date -u +%FT%TZ)"
      grep -E 'MemFree|^Cached|Dirty' /proc/meminfo | tr -s ' ' | tr '\n' ' '; echo
      ps -eo rss,comm | awk '/mentat-scale|python/{r[$2]+=$1} END{for(k in r) printf "rss_kib[%s]=%d ", k, r[k]; print ""}'
    } >> "$f"
    sleep 10
  done
}

# ---------------------------------------------------------------- embedded
run_embedded() {  # DATA SCALE
  local d=$1 sc=$2 st="$WORK/embedded-$2.db" n; n=$(mget "$d" n_datoms)
  if [ "$PHASE" != bench ]; then
    log "embedded: load $sc"
    local rc=0
    "$RUNNER" load "$d" "$st" > "$OUT/logs/embedded-load-$sc.json" 2> "$OUT/logs/embedded-load-$sc.log" || rc=$?
    load_row embedded "$sc" "$n" "$st" || return 0
    [ $rc -eq 0 ] || return 0
    rm -f "$WORK/mutated-embedded-$sc"
  fi
  log "embedded: check $sc"
  # shellcheck disable=SC2046
  if ! $PY "$HERE/bench.py" check embedded "$d" "$st" $(pw "embedded-$sc") >> "$CHECKS" 2>&1; then FAILED=1; log "embedded: CHECK FAILED"; return 0; fi
  [ "$PHASE" = load ] && return 0
  local scens=${SCENARIOS// /,}
  [ -n "$scens" ] && "$RUNNER" bench "$st" "$d" "$sc" "$REPS" 1 "$scens" "$MIN_S" "$MAX_S" "$MIN_N" "$PROBE_S" >> "$RAW" 2>> "$OUT/logs/embedded-$sc.log"
  if has "$EXTRA" concurrency_sweep; then
    log "embedded $sc concurrency_sweep"
    "$RUNNER" bench "$st" "$d" "$sc" "$REPS" "${CLIENTS// /,}" concurrency_sweep "$MIN_S" "$MAX_S" "$MIN_N" "$PROBE_S" >> "$RAW" 2>> "$OUT/logs/embedded-$sc.log"
  fi
  if has "$EXTRA" cold_vs_warm; then
    sync; echo 3 | sudo tee /proc/sys/vm/drop_caches >/dev/null || true
    "$RUNNER" coldwarm "$st" "$d" "$sc" point_lookup,ref_traversal,pull,aggregate >> "$RAW" 2>> "$OUT/logs/embedded-$sc.log"
  fi
  if has "$EXTRA" write_mixed; then
    log "embedded $sc write_mixed"
    mutated "embedded-$sc"
    "$RUNNER" mixed "$st" "$d" "$sc" "$REPS" "$MIXED_READERS" "$MIXED_S" >> "$RAW" 2>> "$OUT/logs/embedded-$sc.log"
    $PY "$HERE/bench.py" check embedded "$d" "$st" --post-write >> "$CHECKS" 2>&1 || { FAILED=1; log "embedded: POST-WRITE CHECK FAILED"; }
  fi
}

load_row() {  # BACKEND SCALE N STORE: loads.csv row from STORE.load.json
  local be=$1 sc=$2 n=$3 st=$4
  [ -f "$st.load.json" ] || { echo "$be,$sc,$n,,,,1,load crashed (see logs)" >> "$LOADS"; log "$be: load failed"; return 1; }
  $PY - "$st.load.json" "$be" "$sc" "$n" >> "$LOADS" <<'EOF'
import json, sys
j = json.load(open(sys.argv[1])); be, sc, n = sys.argv[2:]
if j.get("ceiling"):
    print(f"{be},{sc},{n},{j['elapsed_s']:.1f},{j['datoms_per_s']:.0f},,1,"
          f"load cap hit after ~{j['datoms_loaded_est']:.0f} datoms ({j['txs']} txs)")
else:
    print(f"{be},{sc},{n},{j['load_s']:.1f},{int(n) / j['load_s']:.0f},{j['store_bytes']},0,")
EOF
  ! grep -q '"ceiling"' "$st.load.json"
}

# ---------------------------------------------------------------- main
export HERE
env_txt
knobs_txt
log "results -> $OUT"
LAST=""
for sc in $SCALES; do
  d=$(gen "$sc"); LAST=$sc
  [ "$PHASE" = sustained ] && continue
  grep -q "^$sc: " "$OUT/sizes.txt" 2>/dev/null || echo "$sc: $(mget "$d" n_datoms) datoms ($(mget "$d" n_users) users, $(mget "$d" n_issues) issues, $(mget "$d" n_hist) history updates)" >> "$OUT/sizes.txt"
  for be in $BACKENDS; do
    case $be in
      embedded) run_embedded "$d" "$sc" ;;
      *) log "unknown backend $be" ;;
    esac
  done
done

if [ "$SUSTAINED_S" -gt 0 ] && [ -n "$LAST" ] && [ "$PHASE" != load ]; then
  d=$(gen "$LAST")
  if has "$BACKENDS" embedded && [ -f "$WORK/embedded-$LAST.db" ]; then
    log "embedded $LAST sustained ${SUSTAINED_S}s"
    mutated "embedded-$LAST"
    sampler embedded "$LAST" & sp=$!
    "$RUNNER" mixed "$WORK/embedded-$LAST.db" "$d" "$LAST" 1 "$SUSTAINED_CLIENTS" "$SUSTAINED_S" \
       "$OUT/logs/embedded-sustained-windows-$LAST.csv" >> "$RAW" 2>> "$OUT/logs/embedded-$LAST.log"
    kill $sp 2>/dev/null || true
  fi
fi

$PY "$HERE/bench.py" medians "$RAW" "$OUT/timings.csv"
$PY "$HERE/report.py" "$OUT" > "$OUT/summary.md" || log "report.py failed"
for f in "$OUT"/logs/*.log "$OUT"/logs/*.txt; do [ -s "$f" ] && [ "$(stat -c %s "$f")" -gt 1048576 ] && gzip -f "$f"; done
log "done: $OUT (checks: $(grep -c PASS "$CHECKS" 2>/dev/null || echo 0) pass, $(grep -c FAIL "$CHECKS" 2>/dev/null || echo 0) fail)"
exit $FAILED
