#!/usr/bin/env bash
# Version of this build, from Cargo.toml and git: the same everywhere (GitHub
# Actions, the Pi), without committing anything.
#
#   MAJOR.MINOR  from `version` in Cargo.toml (change it by hand for a milestone)
#   PATCH        PATCH of Cargo.toml + commits since the last change of that line
#
# e.g. Cargo.toml says 0.5.0: the commit that set it is 0.5.0, the next one 0.5.1...
# With changes not committed yet the version ends with "+mod".
#
# Uso: tools/version.sh            → 0.5.3   (HEAD)
#      tools/version.sh <commit>   → la versione che aveva quel commit (es. l'ultimo che ha
#                                    cambiato il firmware: è la versione del firmware)

set -euo pipefail
cd "$(dirname "$0")/.."

commit=${1:-HEAD}
base=$(git show "$commit:Cargo.toml" | sed -n 's/^version *= *"\([0-9]*\.[0-9]*\.[0-9]*\)".*/\1/p' | head -1)
[[ -n $base ]] || { echo "version.sh: no MAJOR.MINOR.PATCH version in Cargo.toml" >&2; exit 1; }

# the history is needed to count the commits (GitHub Actions: fetch-depth: 0)
if [[ $(git rev-parse --is-shallow-repository) == true ]]; then
    echo "version.sh: shallow clone, the commits cannot be counted (use fetch-depth: 0)" >&2
    exit 1
fi

# last commit that changed the `version = ...` line of the package (-G: added or removed line)
since=$(git log -1 --format=%H -G'^version *=' "$commit" -- Cargo.toml)
if [[ -z $since ]]; then
    echo "version.sh: no commit sets the version in Cargo.toml" >&2
    exit 1
fi
commits=$(git rev-list --count "$since..$commit")

version="${base%.*}.$(( ${base##*.} + commits ))"
if [[ $commit == HEAD && -n $(git status --porcelain --untracked-files=no) ]]; then
    version+="+mod"
fi
echo "$version"
