#!/usr/bin/env bash
# After a release, merges main back into dev so that the next release never conflicts
# (docs/design.md, "Branches and releases"). Run it in a clone whose origin may push to dev.
#
#   reconcile.sh <main-commit>
#
# - A merge, never a rebase, and a plain push: dev is never force-pushed, so a dev that moved in the
#   meantime rejects the push and the merge is made again on top of it, three times at most.
# - dev that already contains the commit is left alone, so a rerun changes nothing.
# - A real conflict leaves dev as it was, opens an issue (or comments on the open one) and fails.
#
# Environment: GH_TOKEN and GH_REPO (or a clone of the repository) for the issue.
set -euo pipefail

die() {
  echo "error: $*" >&2
  exit 1
}

[ $# -eq 1 ] || die "usage: reconcile.sh <main-commit>"
main_commit=$1
[[ $main_commit =~ ^[0-9a-f]{40}$ ]] || die "\"$main_commit\" is not a full commit hash"

# The merge commit is written by the workflow, not by a person.
git_bot() {
  git -c user.name='github-actions[bot]' \
    -c user.email='41898282+github-actions[bot]@users.noreply.github.com' \
    -c core.hooksPath=/dev/null "$@"
}

git fetch --quiet --no-tags origin main dev
git cat-file -e "$main_commit^{commit}" || die "$main_commit is not in the repository"
git merge-base --is-ancestor "$main_commit" origin/main || die "$main_commit is not on main"

report_conflict() {
  local files=$1 title body number short=${main_commit:0:7}
  title="Merge main into dev: conflict at $short"
  body="Merging main ($main_commit) back into dev after a release conflicts in:

$files

dev was left unchanged. Resolve it in a pull request from a work branch into dev that merges
main, then merge it without squashing so that main becomes an ancestor of dev again."
  number=$(gh issue list --state open --search "\"$title\" in:title" --json number --jq '.[0].number // empty')
  if [ -n "$number" ]; then
    gh issue comment "$number" --body "The conflict is still there: $body"
  else
    gh issue create --title "$title" --body "$body"
  fi
}

attempt=1
while [ "$attempt" -le 3 ]; do
  if git merge-base --is-ancestor "$main_commit" origin/dev; then
    echo "dev already contains $main_commit; nothing to merge"
    exit 0
  fi
  git checkout --quiet --detach origin/dev
  if ! git_bot merge --no-ff --no-edit -m "chore(release): merge main back into dev" "$main_commit"; then
    files=$(git diff --name-only --diff-filter=U)
    git merge --abort
    report_conflict "${files:-unknown files}"
    die "merging $main_commit into dev conflicts; an issue reports it and dev is unchanged"
  fi
  if git push origin HEAD:refs/heads/dev; then
    echo "merged $main_commit into dev"
    exit 0
  fi
  echo "dev moved while merging; trying again ($attempt of 3)" >&2
  git fetch --quiet --no-tags origin dev
  attempt=$((attempt + 1))
done
die "dev kept moving; run the workflow again"
