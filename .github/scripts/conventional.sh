#!/usr/bin/env bash
# Checks that a pull request title or a commit message starts with a Conventional Commits subject:
# type(scope)!: summary. A pull request merges by squash and its title becomes the commit, so the
# title is checked exactly like a commit.
#
#   conventional.sh [--commit] [file]
#
# The subject is the first line that is neither empty nor a git comment, read from the file or, with
# no file, from standard input. --commit also accepts the merge commits that git writes itself.
# Pass a pull request title through the environment and a pipe, never through the script text:
#   printf '%s\n' "$PR_TITLE" | conventional.sh
set -euo pipefail

readonly PATTERN='^(feat|fix|docs|style|refactor|perf|test|build|ci|chore|revert)(\([a-z0-9._/-]+\))?!?: [^ ]'

commit=false
if [ "${1:-}" = "--commit" ]; then
  commit=true
  shift
fi

if [ $# -gt 0 ]; then
  input=$(cat -- "$1")
else
  input=$(cat)
fi

subject=""
while IFS= read -r line; do
  line=${line%$'\r'}
  case $line in
    '' | '#'*) continue ;;
  esac
  subject=$line
  break
done <<<"$input"

if [ "$commit" = true ] && [[ $subject == "Merge "* ]]; then
  exit 0
fi

if [[ ! $subject =~ $PATTERN ]]; then
  echo 'error: start with a Conventional Commits subject, type(scope): summary, for example "fix(sync): keep the clone when a merge conflicts".' >&2
  echo '       Types: feat, fix, docs, style, refactor, perf, test, build, ci, chore, revert. The scope is optional and lowercase.' >&2
  echo "       Got: ${subject:-nothing}" >&2
  exit 1
fi
