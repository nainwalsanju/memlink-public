#!/usr/bin/env bash
set -euo pipefail

bin="${1:-./target/debug/memlink}"
logs="$(mktemp -d)"
host_pid=""
cleanup() {
  if [[ -n "$host_pid" ]]; then
    kill "$host_pid" 2>/dev/null || true
  fi
  rm -f -- "$logs/host" "$logs/client" "$logs/interrupt" "$logs/refusal"
  rmdir -- "$logs"
}
trap cleanup EXIT

timeout 10s "$bin" host --bind 127.0.0.1:0 --slab-bytes 131072 > "$logs/host" 2>&1 &
host_pid=$!
address=""
for attempt in {1..100}; do
  address=$(sed -n 's/^Listening on \(127\.0\.0\.1:[0-9][0-9]*\) with .*$/\1/p' "$logs/host")
  if [[ -n "$address" ]]; then
    break
  fi
  if ! kill -0 "$host_pid" 2>/dev/null; then
    break
  fi
  sleep 0.02
done
cat "$logs/host"
test -n "$address"
NO_COLOR=1 timeout 5s "$bin" join "$address" | tee "$logs/client"
grep -Fq 'Verified 24 bytes after write and read.' "$logs/client"
wait "$host_pid"
host_pid=""
tail -n 1 "$logs/host"
grep -Fq 'Loopback host stopped cleanly.' "$logs/host"

# Send SIGINT to the host directly for compatibility with uutils timeout on WSL.
timeout --foreground --preserve-status --signal=INT --kill-after=2s 1s \
  "$bin" host --bind 127.0.0.1:0 > "$logs/interrupt"
cat "$logs/interrupt"
grep -Fq 'Loopback host stopped cleanly.' "$logs/interrupt"

expect_refusal() {
  local expected="$1" status=0
  shift
  timeout 3s "$bin" "$@" > "$logs/refusal" 2>&1 || status=$?
  cat "$logs/refusal"
  test "$status" -eq 1
  grep -Fq "$expected" "$logs/refusal"
}

for command in status top build swap benchmark disconnect; do
  expect_refusal "$command is not implemented" "$command"
done
for action in on off status; do
  expect_refusal "docker $action is not implemented" docker "$action"
done
expect_refusal 'loopback prototype requires 127.0.0.1' host --bind 0.0.0.0:0
expect_refusal 'loopback prototype requires 127.0.0.1' join 0.0.0.0:8443
expect_refusal 'invalid slab size' host --bind 127.0.0.1:0 --slab-bytes 16777217
printf 'Process proof and refusal checks passed.\n'
