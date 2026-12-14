# Executed by the authenticated workstation's Bash over SSH stdin.
set -euo pipefail
unset DOCKER_CONTEXT DOCKER_HOST DOCKER_TLS_VERIFY
operation="$1"
access="$2"
shift 2

user_socket="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/docker.sock"
if [[ "$access" == sudo ]]; then
  engine=(sudo -n docker --host unix:///var/run/docker.sock)
elif [[ -S "$user_socket" ]]; then
  engine=(docker --host "unix://$user_socket")
else
  engine=(docker --host unix:///var/run/docker.sock)
fi

if [[ "$operation" == check ]]; then
  exec timeout --kill-after=2s 12s "${engine[@]}" version \
    --format 'Docker {{.Server.Version}} ({{.Server.Os}}/{{.Server.Arch}})'
fi

cpus="$1"
memory_mib="$2"
seconds="$3"
shift 3
job="memlink-$(cat /proc/sys/kernel/random/uuid)"

cleanup() {
  local status="$?" label=""
  trap - EXIT
  if ((status != 0)); then
    label=$(timeout --kill-after=1s 3s "${engine[@]}" container inspect \
      --format '{{ index .Config.Labels "io.memlink.job" }}' "$job" 2>/dev/null) || label=""
    if [[ "$label" == "$job" ]]; then
      timeout --kill-after=1s 6s "${engine[@]}" container stop --time 2 "$job" >/dev/null \
        || printf 'MemLink could not stop job %s\n' "$job" >&2
    fi
  fi
  exit "$status"
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

printf 'MemLink remote job %s\n' "$job" >&2
timeout --kill-after=4s "${seconds}s" "${engine[@]}" run \
  --rm --init --pull never --network none --cap-drop ALL --security-opt no-new-privileges \
  --read-only --tmpfs /tmp:rw,nosuid,nodev,mode=1777,size=64m --user 65532:65532 \
  --log-driver none --pids-limit 128 --cpus "$cpus" --memory "${memory_mib}m" \
  --name "$job" --label "io.memlink.job=$job" -- "$@"
