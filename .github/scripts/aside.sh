#!/usr/bin/env bash
# Runs a command beside the steps that follow, for one that mostly waits:
#
#   aside.sh start <folder> <command> [arguments]   starts it and returns at once; its output goes to
#                                                   <folder>
#   aside.sh finish <folder>                        waits for it, prints its output and ends with its
#                                                   exit code
#
# A command that never ends keeps `finish` waiting, so its step needs a time limit.
set -euo pipefail

die() {
  echo "::error::$*" >&2
  exit 1
}

start() {
  local folder=$1
  shift
  mkdir -p "$folder"
  rm -f "$folder/status"
  (
    status=0
    "$@" > "$folder/output" 2>&1 < /dev/null || status=$?
    # Renamed into place, so that `finish` never reads a file without its number.
    echo "$status" > "$folder/status.new"
    mv "$folder/status.new" "$folder/status"
  ) > /dev/null 2>&1 &
}

finish() {
  local folder=$1
  [ -d "$folder" ] || die "nothing was started in $folder"
  until [ -f "$folder/status" ]; do sleep 1; done
  cat "$folder/output"
  return "$(cat "$folder/status")"
}

case "${1:-}" in
  start)
    [ $# -ge 3 ] || die "usage: aside.sh start <folder> <command> [arguments]"
    shift
    start "$@"
    ;;
  finish)
    [ $# -eq 2 ] || die "usage: aside.sh finish <folder>"
    finish "$2"
    ;;
  *) die "usage: aside.sh start|finish <folder> [command]" ;;
esac
