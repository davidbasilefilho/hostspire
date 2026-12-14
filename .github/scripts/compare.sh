#!/bin/bash
# compare.sh <base program> <candidate program> <minutes> <base first: 1 or 0>: the processor time of
# each, taking turns on one machine, as a share of one core.
set -eu
base=$1 candidate=$2 minutes=$3 first=$4
seconds_of() { ps -o time= -p "$1" | awk -F'[:.]' '{ print ($1 * 60 + $2) + $3 / 100 }'; }
one() {
  rm -rf "$HOME/Library/Application Support/hostspire"
  "$2" run > run.out 2> run.err &
  local pid=$!
  sleep 60
  local before after
  before=$(seconds_of "$pid")
  sleep $((minutes * 60))
  after=$(seconds_of "$pid")
  awk -v n="$1" -v a="$before" -v b="$after" -v s=$((minutes * 60)) -v c="$(sysctl -n hw.logicalcpu)" \
    'BEGIN { printf "RESULT %s core %.3f machine %.3f\n", n, 100 * (b - a) / s, 100 * (b - a) / s / c }'
  kill "$pid"
  wait "$pid" || true
  sleep 10
}
for _ in 1 2; do
  if [ "$first" = 1 ]; then
    one base "$base"
    one candidate "$candidate"
  else
    one candidate "$candidate"
    one base "$base"
  fi
done
