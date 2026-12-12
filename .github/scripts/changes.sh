#!/usr/bin/env bash
# Tells what a change needs validated, from the paths it touches (one per line on standard input):
#
#   code=true|false      false only when every path is documentation that no build, test or
#                        archive reads: docs/ and AGENTS.md. README.md is not among them, because
#                        a repository test checks its sections and the archives ship it.
#   platform=true|false  true unless the change stays inside apps/ or is documentation, so Miri and
#                        AddressSanitizer on hostspire-platform run when something that can change
#                        its result changed.
#
# An empty list means the paths are unknown, and unknown means validating everything.
set -euo pipefail

code=false
platform=false
seen=false
while IFS= read -r path || [ -n "$path" ]; do
  path=${path%$'\r'}
  [ -n "$path" ] || continue
  seen=true
  case $path in
    docs/* | AGENTS.md) ;;
    apps/*) code=true ;;
    *)
      code=true
      platform=true
      ;;
  esac
done

if [ "$seen" = false ]; then
  code=true
  platform=true
fi
echo "code=$code"
echo "platform=$platform"
