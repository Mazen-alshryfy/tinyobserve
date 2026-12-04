#!/usr/bin/env bash
set -euo pipefail

# Workspace line coverage floor in percent. Only ever raise it.
floor=95

cd "$(dirname "$0")/.."
# Merges the Gate's default, no-default-features and fault-injection runs so cfg-gated code counts.
cargo llvm-cov clean --workspace
cargo llvm-cov --no-report --workspace --locked
cargo llvm-cov --no-report -p tinyobserve --no-default-features --locked
cargo llvm-cov --no-report -p tinyobserve --features fault-injection --locked --test ingest --test alerting
cargo llvm-cov report
measured=$(cargo llvm-cov report --json --summary-only | jq -e '.data[0].totals.lines.percent | numbers')
shown=$(awk -v m="$measured" 'BEGIN { printf "%.2f", int(m * 100) / 100 }')
below=$(awk -v m="$measured" -v f="$floor" 'BEGIN { print (m < f) }')

if [ "$below" = 1 ]; then
  echo "Line coverage ${shown}% is below the floor of ${floor}%" >&2
else
  echo "Line coverage ${shown}% meets the floor of ${floor}%"
fi

if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
  echo "Line coverage: ${shown}% (floor ${floor}%)" >> "$GITHUB_STEP_SUMMARY"
fi

exit "$below"
