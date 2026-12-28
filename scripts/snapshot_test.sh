#!/usr/bin/env bash
# Tests a compiling copy of the tree, apart from edits other people or agents are making.
# usage: scripts/snapshot_test.sh OUTFILE CRATE... [-- CARGO_TEST_ARGS...]
#   e.g. scripts/snapshot_test.sh .tmp/out.txt busbar-api -- --test unwired_probe
# One run at a time; build retries are logged to OUTFILE.log.
cd "$(dirname "$0")/.." || exit 1
root=$PWD
out=$1
shift
crates=()
while (($#)) && [[ $1 != -- ]]; do
  crates+=(-p "$1")
  shift
done
shift
snap=$root/.tmp/snapb
tmp=/var/tmp/busbar-snap  # short: unix socket paths must stay under 108 bytes
mkdir -p "$snap" "$tmp/data"
exec 9> "$root/.tmp/snap.lock"
flock 9
export CARGO_TARGET_DIR=$root/target-snap CARGO_BUILD_JOBS=2 TMPDIR=$tmp DATA_DIR=$tmp/data
: > "$out.log"
built=
for try in {1..30}; do
  rsync -a --delete --exclude '/target*' --exclude '/.tmp' --exclude '/graft' --exclude '/.git' \
    --exclude '/bench/target' ./ "$snap"/
  if (cd "$snap" && cargo test "${crates[@]}" "$@" --no-run) > "$out.build" 2>&1; then
    built=1
    break
  fi
  echo "try $try: $(grep -E '^error' -A1 "$out.build" | head -4 | tr '\n' ' ' | cut -c1-240)" >> "$out.log"
  sleep 45
done
if [[ -z $built ]]; then
  echo "tree never compiled, see $out.build" | tee "$out"
  exit 1
fi
(cd "$snap" && timeout 1800 cargo test "${crates[@]}" --no-fail-fast "$@") > "$out.raw" 2>&1
{
  grep -E '^test result:' "$out.raw" | awk '{p+=$4; f+=$6} END {print "passed="p+0" failed="f+0}'
  grep -E '^test .* FAILED$' "$out.raw" | sort -u
  awk '/^---- .* stdout ----/{p=1;n=0} p{print substr($0,1,500); n++} n>8{p=0}' "$out.raw" | head -200
} > "$out"
