#!/usr/bin/env bash
# Run inside a disposable Linux container with --network none.
set -euo pipefail

if [[ ! -f /.dockerenv || "$(ls /sys/class/net)" != lo || "$(id -u)" != 0 ]]; then
  printf 'Use a disposable Docker container with --network none and its default root user.\n' >&2
  exit 1
fi
if [[ -e /root/.ssh/config || -L /root/.ssh/config ]]; then
  printf 'The proof needs a fresh container without an existing SSH client config.\n' >&2
  exit 1
fi
set -o noclobber
bin="$(realpath "${1:-./target/debug/memlink}")"
gpu_mode="${2:-}"
if [[ -n "$gpu_mode" && "$gpu_mode" != --gpu ]]; then
  printf 'Usage: bash prove_native_ssh.sh [memlink-binary] [--gpu]\n' >&2
  exit 2
fi
test -x "$bin"
scripts="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"

proof="$(mktemp -d)"
mkdir -p /run/sshd /root/.ssh "$proof/workspace"
chmod 700 /root/.ssh
useradd --create-home --shell /bin/bash memlink-proof
passwd -d memlink-proof > /dev/null
ssh-keygen -q -N '' -t ed25519 -f "$proof/host"
ssh-keygen -q -N '' -t ed25519 -f "$proof/client"
install -d -m 0700 -o memlink-proof -g memlink-proof "/home/memlink-proof/.ssh"
install -m 0600 -o memlink-proof -g memlink-proof "$proof/client.pub" "/home/memlink-proof/.ssh/authorized_keys"
cat > /root/.ssh/config <<EOF
Host memlink-proof memlink-proof-unpinned
    HostName 127.0.0.1
    Port 22445
    User memlink-proof
    IdentityFile $proof/client
    IdentitiesOnly yes
    GlobalKnownHostsFile /dev/null
Host memlink-proof
    UserKnownHostsFile $proof/known
Host memlink-proof-unpinned
    UserKnownHostsFile /dev/null
EOF
printf '[127.0.0.1]:22445 %s\n' "$(cut -d' ' -f1,2 "$proof/host.pub")" > "$proof/known"
/usr/sbin/sshd -D -e -f /dev/null -o ListenAddress=127.0.0.1 -p 22445 \
  -h "$proof/host" -o PasswordAuthentication=no -o KbdInteractiveAuthentication=no \
  -o PermitRootLogin=no > "$proof/sshd.log" 2>&1 &
sshd_pid=$!
trap 'kill "$sshd_pid" 2>/dev/null || true' EXIT
for attempt in {1..30}; do
  if ssh -T -o BatchMode=yes memlink-proof true 2>/dev/null; then break; fi
  sleep 0.05
done
ssh -T -o BatchMode=yes memlink-proof true

cd "$proof/workspace"
git init -q
cat > build.c <<'EOF'
#include <stdio.h>
int main(void) { puts("staged working copy"); }
EOF
printf 'stable input\n' > notes.txt
git add -- build.c notes.txt

"$bin" run --on memlink-proof --workspace . --cache --output built --out-dir cold -- cc build.c -o built 2>&1 | tee cold.log
grep -Eq 'uploaded [1-9][0-9]* bytes in 2 files, 0 reused' cold.log
test "$(./cold/built)" = 'staged working copy'
"$bin" run --on memlink-proof --workspace . --cache --output built --out-dir warm -- cc build.c -o built 2>&1 | tee warm.log
grep -Fq 'uploaded 0 bytes in 0 files, 2 reused' warm.log
printf '// Change one tracked file\n' >> build.c
"$bin" run --on memlink-proof --workspace . --cache --output built --out-dir edited -- cc build.c -o built 2>&1 | tee edited.log
grep -Eq 'uploaded [1-9][0-9]* bytes in 1 files, 1 reused' edited.log

"$bin" run --on memlink-proof --output clip.mp4 --out-dir video -- \
  ffmpeg -hide_banner -loglevel error -f lavfi -i testsrc=size=160x90:rate=12 \
  -t 1 -threads 1 -c:v mpeg4 -pix_fmt yuv420p clip.mp4
ffprobe -v error -select_streams v:0 -show_entries stream=codec_name,width,height -of csv=p=0 video/clip.mp4 | grep -Fx 'mpeg4,160,90'
"$bin" run --on memlink-proof --input notes.txt -- sha256sum notes.txt | tee digest.log
grep -Fx "$(sha256sum notes.txt)" digest.log

remote=("$bin" run --on memlink-proof)
"$bin" worker --local | tee local-profile.json
"$bin" worker --on memlink-proof | tee ssh-profile.json
python3 - <<'PY'
import json
for filename, worker in (("local-profile.json", "local"), ("ssh-profile.json", "memlink-proof")):
    report = json.load(open(filename))
    assert report["worker"] == worker
    profile = report["profile"]
    assert profile["os"] == "linux"
    assert profile["cpu_capacity"] > 0 and profile["available_ram_mib"] > 0
PY

"$bin" run --on memlink-proof-unpinned --on memlink-proof -- id -un 2>&1 | tee route.log
grep -Fq 'Host key verification failed' route.log
grep -Fq 'skipped memlink-proof-unpinned' route.log
grep -Fxq 'memlink-proof' route.log

cp -- "$scripts/prove_compute.py" .
ram_mib="${MEMLINK_PROOF_RAM_MIB:-128}"
if [[ ! "$ram_mib" =~ ^[1-9][0-9]{0,3}$ ]] || ((ram_mib > 2048)); then
  printf 'MEMLINK_PROOF_RAM_MIB must be between 1 and 2048.\n' >&2
  exit 2
fi
compute_start="$(date +%s%N)"
"${remote[@]}" --min-cpus 1 --min-ram-mib "$((ram_mib + 64))" --input prove_compute.py \
  --output compute.json --out-dir compute -- python3 prove_compute.py --ram-mib "$ram_mib"
printf 'CPU/RAM SSH client wall time: %d ms\n' "$(( ($(date +%s%N) - compute_start) / 1000000 ))"
python3 - "$ram_mib" <<'PY'
import hashlib
import json
import sys
ram_mib = int(sys.argv[1])
report = json.load(open("compute/compute.json"))
assert report["worker_user"] == "memlink-proof" and report["cpu_processes"] == 2
assert report["touched_mib"] == ram_mib and report["rss_kib"] >= ram_mib * 1024
assert report["digests"] == [
    hashlib.pbkdf2_hmac("sha256", value, b"memlink-proof", 250_000).hex()
    for value in (b"first workload", b"second workload")
]
print(json.dumps(report))
PY

for test_case in 'cpu --min-cpus 1000000' 'ram --min-ram-mib 1000000000' \
  'gpu --gpu GPU-00000000-0000-0000-0000-000000000000'; do
  read -r test_name option value <<< "$test_case"
  status=0
  "${remote[@]}" "$option" "$value" --input notes.txt -- echo 'unexpected execution' \
    > "$test_name-rejected.log" 2>&1 || status=$?
  test "$status" -eq 1
  grep -Fq 'no worker accepted the job' "$test_name-rejected.log"
  if grep -Eq 'uploaded |unexpected execution' "$test_name-rejected.log"; then
    exit 1
  fi
done

if [[ "$gpu_mode" == --gpu ]]; then
  gpu="$(python3 -c 'import json; print(json.load(open("ssh-profile.json"))["profile"]["nvidia_gpus"][0]["uuid"])')"
  cp -- "$scripts/prove_cuda.py" .
  "${remote[@]}" --gpu "$gpu" --min-vram-mib 128 --input prove_cuda.py \
    --output cuda.json --out-dir cuda -- python3 prove_cuda.py
  python3 - <<'PY'
import json
report = json.load(open("cuda/cuda.json"))
assert report["rows_verified"] == 128 and report["positive_predictions"] == 62
print(json.dumps(report))
PY
fi

if [[ -n "${MEMLINK_LLAMA_EXECUTABLE:-}" || -n "${MEMLINK_LLAMA_MODEL:-}" ]]; then
  test -x "$MEMLINK_LLAMA_EXECUTABLE"
  cp -- "$MEMLINK_LLAMA_MODEL" story.gguf
  "${remote[@]}" --min-ram-mib 192 --input story.gguf -- \
    "$MEMLINK_LLAMA_EXECUTABLE" -m story.gguf -ngl 0 -t 2 -n 24 \
    --no-conversation --simple-io --temp 0 -p 'Once upon a time' \
    > story.txt 2> story.log
  grep -Fq 'Once upon a time' story.txt
  test "$(wc -w < story.txt)" -ge 12
  cat story.txt
  printf 'Offline llama.cpp inference proof passed.\n'
fi

status=0
"$bin" run --on memlink-proof --on memlink-proof-unpinned -- sh -c 'exit 37' 2>&1 | tee status.log || status=$?
test "$status" -eq 37
if grep -Fq 'skipped memlink-proof-unpinned' status.log; then
  exit 1
fi
status=0
"$bin" run --on memlink-proof --timeout-secs 1 -- sleep 20 || status=$?
test "$status" -eq 124
printf 'Native SSH proof passed.\n'
