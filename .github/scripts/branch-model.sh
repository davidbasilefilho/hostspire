#!/usr/bin/env bash
# The branch model: work branches target dev, and only dev targets main.
#
#   branch-model.sh <base> <head>
#
# Pass the branch names through the environment, quoted, never through the script text:
#   branch-model.sh "$BASE_REF" "$HEAD_REF"
set -euo pipefail

fail() {
  echo "error: $*" >&2
  exit 1
}

[ $# -eq 2 ] || fail "usage: branch-model.sh <base> <head>"
base=$1
head=$2
[ -n "$base" ] && [ -n "$head" ] || fail "the base and the head branch must have names"

case $base in
  main)
    [ "$head" = dev ] || fail "only dev may open a pull request into main; this one comes from $head"
    ;;
  dev)
    case $head in
      main | dev) fail "a pull request into dev comes from a work branch, not from $head" ;;
    esac
    ;;
  *)
    fail "pull requests target dev, and only dev targets main; this one targets $base"
    ;;
esac
echo "$head into $base is allowed"
