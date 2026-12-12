#!/usr/bin/env bash
# Decides whether a commit needs validating, so that content that already passed is not validated
# again when it reaches dev or main.
#
#   validated.sh <commit> [<commit before the push>]
#
# Prints validated=true|false, and with a commit before the push also skip=true|false and
# dependencies=true|false.
#
# validated=true needs proof: a commit with exactly the same Git tree, which is the commit itself, a
# parent or the head of a pull request merged into it, has a run of this repository's own validation
# (validation.yml, or dev.yml and stable.yml, which call it) whose "validation" job recorded that the
# whole tree passed. A missing, failed, cancelled, partial or unreadable result is not proof, and
# neither is a result from another repository or another workflow; the answer is then false and the
# caller validates. The script never fails because GitHub could not be read, for the same reason.
#
# skip=true says the push carries nothing to validate or release: a merge whose tree is its first
# parent's tree (main merged back into dev), or a change that touches only documentation.
#
# dependencies=true says the push changed Cargo.lock, a Cargo.toml, mise.toml or mise.lock, so the
# build cache of the branch is out of date. A list of files that cannot be read counts as changed.
#
# Environment: GH_TOKEN and GITHUB_REPOSITORY (GH_REPO). The token needs read access to actions,
# contents and pull requests.
set -uo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repository=${GH_REPO:-${GITHUB_REPOSITORY:-}}
commit=${1:-}
before=${2:-}
limit=12 # commits to look at, which is far more than a chain of squash merges is long

result() { # validated [skip dependencies]
  echo "validated=$1"
  if [ $# -ge 3 ]; then
    echo "skip=$2"
    echo "dependencies=$3"
  fi
  exit 0
}

if [[ ! $commit =~ ^[0-9a-f]{40}$ ]] || [[ ! $repository =~ ^[A-Za-z0-9._-]+/[A-Za-z0-9._-]+$ ]]; then
  echo "usage: validated.sh <commit> [<before>]; GITHUB_REPOSITORY must be owner/name" >&2
  if [ -n "$before" ]; then result false false true; fi
  result false
fi

api() { gh api "repos/$repository/$1" --jq "$2" 2>/dev/null; }

# "<tree> <parent>..." of a commit.
info() { api "commits/$1" '.commit.tree.sha + " " + ([.parents[].sha] | join(" "))'; }

# True when a run of this repository's own workflows recorded that the whole tree passed.
has_proof() {
  local id path owner
  while IFS=$'\t' read -r id path owner; do
    [ "$owner" = "$repository" ] || continue
    [[ $path =~ ^\.github/workflows/(validation|dev|stable)\.yml($|@) ]] || continue
    if [ -n "$(api "actions/runs/$id/jobs?per_page=100" \
      '.jobs[] | select(.name | endswith("validation")) | .steps[] | select(.name == "Whole tree validated" and .conclusion == "success") | .name')" ]; then
      return 0
    fi
  done < <(api "actions/runs?head_sha=$1&per_page=100" \
    '.workflow_runs[] | [.id, .path, .head_repository.full_name] | @tsv')
  return 1
}

validated=false
if tree_and_parents=$(info "$commit") && [ -n "$tree_and_parents" ]; then
  # shellcheck disable=SC2086
  set -- $tree_and_parents
  want=$1
  skip_merge=false
  if [ $# -eq 3 ]; then
    # A merge: no new content when its tree is its first parent's tree.
    first=$(info "$2" | cut -d' ' -f1)
    [ -n "$first" ] && [ "$first" = "$want" ] && skip_merge=true
  fi

  queue=("$commit")
  index=0
  while [ "$index" -lt "${#queue[@]}" ] && [ "$index" -lt "$limit" ]; do
    current=${queue[$index]}
    index=$((index + 1))
    current_info=$(info "$current") || continue
    # shellcheck disable=SC2086
    set -- $current_info
    [ "${1:-}" = "$want" ] || continue
    if has_proof "$current"; then
      validated=true
      break
    fi
    shift
    queue+=("$@")
    while read -r head owner; do
      [ "$owner" = "$repository" ] && queue+=("$head")
    done < <(api "commits/$current/pulls?per_page=100" \
      '.[] | select(.merged_at != null) | .head.sha + " " + .head.repo.full_name')
  done
fi

[ -n "$before" ] || result "$validated"

skip=${skip_merge:-false}
# A merge with its first parent's tree changes no file; any other list that cannot be read counts as
# a change.
dependencies=true
if [ "$skip" = true ]; then
  dependencies=false
elif [[ $before =~ ^[0-9a-f]{40}$ ]] && [[ ! $before =~ ^0+$ ]]; then
  files=$(api "compare/$before...$commit" '.files[].filename') || files=
  count=$(printf '%s\n' "$files" | grep -c . || true)
  # GitHub lists at most 300 files, so a longer list is incomplete and says nothing.
  if [ "$count" -gt 0 ] && [ "$count" -lt 300 ]; then
    classified=$(printf '%s\n' "$files" | bash "$here/changes.sh")
    if [ "$(sed -n 's/^code=//p' <<<"$classified")" = false ]; then skip=true; fi
    dependencies=$(sed -n 's/^dependencies=//p' <<<"$classified")
  fi
fi
result "$validated" "$skip" "$dependencies"
