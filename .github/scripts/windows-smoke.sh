#!/usr/bin/env bash
# Drives a built Windows gateway the way a user does: start, health, status, a chat through a
# mock upstream, restart with the data kept, stop.
#   windows-smoke.sh <command that runs busbar.exe>...      (CI: ./busbar.exe; Linux: wine busbar.exe)
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
bin=("$@")
export INITIAL_PASSWORD=win-smoke-pass PORT=20141 HOST=127.0.0.1
base=http://127.0.0.1:$PORT
work=$(mktemp -d)
cd "$work" || exit 1

node "$here/mock-upstream.mjs" > mock.log 2>&1 &
mock=$!

fail() {
  echo "::error title=Windows smoke::$1"
  echo "----- daemon log"
  "${bin[@]}" status
  cat "${APPDATA_LOG:-$work/nowhere}" 2>/dev/null
  echo "----- mock upstream"
  cat mock.log
  "${bin[@]}" stop >/dev/null 2>&1
  kill "$mock" 2>/dev/null
  exit 1
}
step() { echo "== $1"; }

# Output goes to a file: a pipe would also show whether the daemon kept it open (it must not).
busbar() {
  timeout 90 "${bin[@]}" "$@" > out.log 2>&1
  local status=$?
  cat out.log
  log=$(sed -n 's/^ *Log: *//p' out.log | tr -d '\r')
  if [ -n "$log" ] && command -v cygpath >/dev/null; then APPDATA_LOG=$(cygpath -u "$log"); fi
  return $status
}
json() { node -pe "JSON.parse(require('fs').readFileSync(0, 'utf8'))$1"; }
post() { curl -sS --fail-with-body -b jar -c jar -H 'content-type: application/json' -d "$2" "$base$1"; }
health() { curl -fsS -m 5 "$base/api/health"; }
chat() {
  curl -sS --fail-with-body -m 30 -H 'content-type: application/json' -H "authorization: Bearer $key" \
    -d '{"model":"mock/mock-model","messages":[{"role":"user","content":"hi"}]}' "$base/v1/chat/completions"
}

step "start (piped output must end while the daemon runs on)"
# `timeout` wraps the whole pipeline: a daemon holding the pipe must fail the step, not hang it.
piped=$(timeout 90 bash -c 'set -o pipefail; "$@" 2>&1 | cat' _ "${bin[@]}" start) || fail "busbar start failed or never released its output: $piped"
echo "$piped"
log=$(sed -n 's/^ *Log: *//p' <<< "$piped" | tr -d '\r')
if [ -n "$log" ] && command -v cygpath >/dev/null; then APPDATA_LOG=$(cygpath -u "$log"); fi

step "health"
health || fail "GET /api/health never answered"
echo

step "dashboard"
curl -fsS -m 5 "$base/" | grep -qi '<!doctype html' || fail "the dashboard is not served at /"

step "status"
busbar status || fail "busbar status failed"
grep -q 'is running' out.log || fail "status does not report the running daemon"
grep -q 'AppData.Roaming.busbar' out.log || fail "data directory is not %APPDATA%\\busbar"

step "provider, key and chat"
post /api/auth/login "{\"password\":\"$INITIAL_PASSWORD\"}" || fail "login failed"
echo
node_id=$(post /api/provider-nodes '{"name":"Mock","prefix":"mock","apiType":"chat","baseUrl":"http://127.0.0.1:39123/v1","type":"openai-compatible"}' | json .node.id) || fail "provider node was refused"
post /api/providers "{\"provider\":\"$node_id\",\"apiKey\":\"sk-mock\",\"name\":\"mock\"}" || fail "connection was refused"
echo
key=$(post /api/keys '{"name":"smoke"}' | json .key) || fail "API key was not created"
reply=$(chat) || fail "chat request failed: $reply"
grep -q 'hello from the mock upstream' <<< "$reply" || fail "chat reply is not the upstream's: $reply"
echo "$reply"

step "restart keeps the data"
busbar restart || fail "busbar restart failed"
health || fail "no health after restart"
echo
reply=$(chat) || fail "chat after restart failed (provider or key lost?): $reply"
grep -q 'hello from the mock upstream' <<< "$reply" || fail "chat reply after restart is wrong: $reply"

step "stop"
busbar stop || fail "busbar stop failed"
grep -q 'stopped' out.log || fail "stop did not report the daemon stopped"
health && fail "the gateway still answers after stop"
busbar status || fail "status after stop failed"
grep -q 'not running' out.log || fail "status after stop does not say it is stopped"

kill "$mock" 2>/dev/null
echo "Windows smoke test passed"
