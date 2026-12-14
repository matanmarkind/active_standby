#!/usr/bin/env bash
# Runs bench.yml on HEAD, and saves its runs' results as the record for the
# version in Cargo.toml. The runs happen on the ActiveStandby fork, since
# Blacksmith's runners serve only organizations.
set -euo pipefail
cd "$(dirname "$0")/.."

repo=ActiveStandby/active_standby
branch=$(git symbolic-ref --short HEAD)
git push --force --quiet org "HEAD:refs/heads/$branch"

version=$(git show HEAD:Cargo.toml | grep -m1 '^version = ' | cut -d'"' -f2)
record="benches/records/bench-${version//./_}.txt"

url=$(gh workflow run bench.yml -R "$repo" --ref "$branch" | grep -o 'https://\S*/actions/runs/[0-9]*')
run=${url##*/}
echo "Running $url"
# The API can lag the dispatch, so watching right away may 404.
for _ in {1..12}; do
  gh run view "$run" -R "$repo" > /dev/null 2>&1 && break
  sleep 5
done
# A failed job uploads no results, and the others still make the record.
gh run watch "$run" -R "$repo" --interval 60 > /dev/null

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
gh run download "$run" -R "$repo" --pattern 'bench-*' --dir "$tmp"
for dir in "$tmp"/*/; do
  echo "# $(basename "$dir")"
  cat "$dir/bench.txt"
done > "$record"
echo "Saved $(ls "$tmp" | wc -l) runs to $record"
