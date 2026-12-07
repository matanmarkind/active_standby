#!/usr/bin/env bash
# Runs bench.yml on the current branch, and saves its runs' results as the
# record for the version in Cargo.toml.
set -euo pipefail
cd "$(dirname "$0")/.."

# The run benchmarks the branch as pushed, so require that to be HEAD.
branch=$(git symbolic-ref --short HEAD)
git fetch --quiet origin "$branch"
if [[ "$(git rev-parse HEAD)" != "$(git rev-parse FETCH_HEAD)" ]]; then
  echo "HEAD differs from origin/$branch, push it first" >&2
  exit 1
fi

version=$(git show HEAD:Cargo.toml | grep -m1 '^version = ' | cut -d'"' -f2)
record="benches/records/bench-${version//./_}.txt"

url=$(gh workflow run bench.yml --ref "$branch" | grep -o 'https://\S*/actions/runs/[0-9]*')
run=${url##*/}
echo "Running $url"
# The API can lag the dispatch, so watching right away may 404.
for _ in {1..12}; do
  gh run view "$run" > /dev/null 2>&1 && break
  sleep 5
done
gh run watch "$run" --exit-status --interval 60 > /dev/null

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
gh run download "$run" --pattern 'bench-*' --dir "$tmp"
for dir in "$tmp"/*/; do
  echo "# $(basename "$dir")"
  cat "$dir/bench.txt"
done > "$record"
echo "Saved $record"
