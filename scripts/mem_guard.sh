#!/usr/bin/env bash
# Kill the newest compiler/linker/test process before systemd-oomd kills the
# user's terminal. oomd acted at 90% RAM used with swap still free, so only RAM counts here.
# usage: scripts/mem_guard.sh [min_avail_mb=2000]
set -u
min_avail=${1:-2000}
while sleep 1; do
  avail=$(awk '/^MemAvailable:/{print int($2/1024)}' /proc/meminfo)
  swapfree=$(awk '/^SwapFree:/{print int($2/1024)}' /proc/meminfo)
  if (( avail < min_avail )); then
    victim=$(pgrep -n -u "$USER" -x 'rustc|ld.lld|lld|cc' || pgrep -n -u "$USER" -f '/target/debug/deps/' || true)
    if [[ -n $victim ]]; then
      echo "$(date +%T) avail=${avail}MB swapfree=${swapfree}MB kill $victim $(ps -o comm= -p "$victim")"
      kill -9 "$victim"
      sleep 5
    fi
  fi
done
