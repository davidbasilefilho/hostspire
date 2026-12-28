#!/usr/bin/env bash
# Checks that a commit message starts with a Conventional Commits subject: type(scope)!: summary.
# The commit-msg hook calls it. The pull request check asks the same of a title, which becomes the
# squash commit.
#
#   conventional.sh <file>
#
# The subject is the first line that is neither empty nor a git comment. The merge commits that git
# writes itself are accepted too.
set -euo pipefail

readonly PATTERN='^(feat|fix|docs|style|refactor|perf|test|build|ci|chore|revert)(\([a-z0-9._/-]+\))?!?: [^ ]'

input=$(cat -- "$1")

subject=""
while IFS= read -r line; do
  line=${line%$'\r'}
  case $line in
    '' | '#'*) continue ;;
  esac
  subject=$line
  break
done <<<"$input"

if [[ $subject == "Merge "* ]]; then
  exit 0
fi

if [[ ! $subject =~ $PATTERN ]]; then
  echo 'error: start with a Conventional Commits subject, type(scope): summary, for example "fix(sync): keep the clone when a merge conflicts".' >&2
  echo '       Types: feat, fix, docs, style, refactor, perf, test, build, ci, chore, revert. The scope is optional and lowercase.' >&2
  echo "       Got: ${subject:-nothing}" >&2
  exit 1
fi
