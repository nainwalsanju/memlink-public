# MemLink end-to-end proof

Two different paths passed. One sends a real job to a workstation. The other checks a small memory exchange inside one machine.

```mermaid
flowchart TD
    client["MemLink client"]
    ssh["SSH worker runs a command or Docker job"]
    files["Client checks the result and any returned files"]
    host["Memory host holds a small block of RAM"]
    bytes["Client writes and reads back 24 exact bytes"]
    client -->|"Job over SSH"| ssh --> files
    client -->|"Loopback on one machine"| host --> bytes
```

| What to look up | Evidence |
| --- | --- |
| CPU, RAM, GPU, video, and model jobs | [Workload proof](#resource-aware-workload-proof) |
| Docker limits, errors, and cleanup | [Docker job proof](#ssh-docker-batch-job-proof) |
| Memory readback, bad inputs, and shutdown | [Loopback results](#recorded-loopback-results) |
| Time a job took on each physical laptop | [LAN benchmark chart and samples](LAN_BENCHMARKS.md) |

## Baseline and source audit

The original idea arrived as 23 files. Both copies had the same files and SHA-256 hashes, which are fingerprints of the file contents. Before Git was set up, `git status --short --branch --untracked-files=all`, `git branch -avv`, and `git rev-parse --verify HEAD` each exited 128 with `fatal: not a git repository (or any of the parent directories): .git`. The named GitHub repository was unavailable.

The first Git commit stored those files as they were, at `d351702f2c9658b105a8eba899251ef33cb029a2` on `main`. At that point, the repository had no remote. The fixes went into `.worktrees/loopback-proof` on `feature/loopback-proof`.

| Baseline area | File inventory |
| --- | --- |
| Workspace and CI | `Cargo.toml`, `.actrc`, `.env.ci.example`, `.secrets.example`, `.github/workflows/ci.yml` |
| Protocol | `crates/memlink-protocol/Cargo.toml`, `crates/memlink-protocol/src/lib.rs`, `crates/memlink-protocol/src/frame.rs` |
| Core | `crates/memlink-core/Cargo.toml`, `crates/memlink-core/src/lib.rs` |
| CLI | `crates/memlink-cli/Cargo.toml`, `crates/memlink-cli/src/cli.rs`, `crates/memlink-cli/src/main.rs` |
| Prototype configs | `config/memlink-app.toml`, `config/memlink-build.toml`, `config/memlink-docker.toml`, `config/memlink-swap.toml` |
| Scripts and service | `scripts/setup_network_tun.sh`, `scripts/chaos_network.sh`, `scripts/chaos_docker.sh`, `systemd/memlinkd.service` |
| Docs | `README.md`, `docs/QUICKSTART.md` |

| State in the baseline | Source evidence |
| --- | --- |
| Code with tests | The 64-byte message header had build-time checks for size and alignment, big-endian number conversion, and two tests. A missing-docs error blocked those tests on the first commit. Both passed after the build fixes. |
| Code with gaps in testing | The parser checked header length, the protocol marker, version, and part of the checksum. Command codes were handled separately. Unknown flag bits were dropped. Tests for exact network bytes and invalid input were missing. |
| Unfinished code | The core declared `memory`, `transport`, and `spill`, but their files were missing. CLI commands printed messages. After the build fixes, `cargo run --locked -- benchmark` still printed “Running link benchmark diagnostics...” and exited 0 without taking a measurement. The service file referred to a missing `memlinkd` executable. |
| Ideas in the docs | Automatic setup, discovery, PIN pairing, mutual TLS, replay checks, swap, Docker proxy, build scheduling, window streaming, and hardware benchmarks were unverified. The workspace lacked a lockfile, and the Docker config disabled hostname checks. The test scope excluded installer URLs and operational scripts. |

The setup script changes forwarding and firewall rules and leaves the named TUN device absent. The network failure script measures whether ping still works. That tells us about reachability. The Docker failure script reads the configured memory cap from the active Docker context for part of its run. The cap is a setting. Proof of actual memory use and the job's host needs separate checks.

### Protocol findings and fixes

- **Check for broken bytes.** The code used IEEE CRC-32 from `crc32fast`, while the comments called it CRC32C. The old check covered bytes `0..36`, so a changed queue ID outside that range could pass. It also left the message body unchecked. Version 2 checks header bytes `0..36` and `40..64`, plus the exact length and checksum of the body. The test string `123456789` gives `0xcbf43926`. [crc32fast upstream](https://github.com/srijs/rust-crc32fast)
- **Read ordinary network buffers.** The Rust header still occupies 64 bytes and has 64-byte alignment in memory. Byte-level tests check fields such as the command code, offsets, flags, and reserved bytes. The parser uses Zerocopy's safe owned read to copy the header from a buffer at any alignment.
- **Stop on invalid input.** Reject a bad protocol marker, version, command code, flags, reserved bytes, or checksum. Reject a body above 64 KiB before allocating space or reading it. A short message ends when the stream closes or the deadline is reached. Checked math keeps reads and writes inside the memory block.
- **Agree on version before exchanging data.** The first message is a version 2 Hello at sequence 1, followed by an acknowledgment (Ack). Requests then count upward. Their block offsets use 4,096-byte units. A read sends a four-byte big-endian length and gets data in its Ack. A heartbeat or write gets an empty Ack. The host requires zero session and queue IDs and allows the checksum flag. It tries to send an error before closing. An older peer might be unable to read that v2 error.
- **Bound time and memory.** The host serves one client with a memory block of 1 byte to 16 MiB. Connect, read, and write each have a three-second deadline. The read limit covers the whole message, so sending a few bytes at a time still reaches the deadline. The client drops a failed connection. A clean disconnect after the handshake or Ctrl+C releases the block.

## Environment

- Build and primary runtime verification on Windows 11 Home Single Language build 26300. Docker Desktop 4.101.0 / Engine 29.10.1, `desktop-linux`, `linux/amd64`.
- Builder and primary test container on Debian 12.15, Linux `6.18.58.1-microsoft-standard-WSL2`, Rust and Cargo 1.100.1, rustfmt 1.11.0-stable and Clippy 0.1.100.
- The second machine was reached through its existing SSH login. Its Ubuntu WSL distribution ran Docker Engine 29.10.1 and the release test bundle in Debian 12.15 on Linux `6.18.58.1-microsoft-standard-WSL2`. Its test container had no external network, 1 CPU and 128 MiB. SSH transferred the bundle. MemLink traffic stayed on the container's own loopback.
- The primary and second-host proofs used disposable containers and no published ports. The second machine used an existing noninteractive Docker sudo permission. The first run on that machine fetched the small Debian runtime image. Builds, toolchain installation and Cargo caches stayed inside Docker.

## Reproduce the baseline and final suite

Run from PowerShell. Build the toolchain image once. The published Rust base image initially lacked rustfmt and Clippy. The derived image adds both inside Docker.

```powershell
$memlinkDockerfile = @'
FROM rust@sha256:e8e9a26557403bec5a37ba8b0c3f57ec0992f984ade7dee820071ab418a86b85
RUN rustup component add rustfmt clippy
'@
($memlinkDockerfile -replace "`r", "") | docker build --tag "memlink-audit-rust:1.100.1" -
```

To reproduce the original failures, check out the original snapshot commit in a separate worktree. If the package cache is empty, let the build container reach the Cargo registry. Replace the wrapper's Bash body with the one below. It runs each check and prints the exit code, including failures.

```bash
set -u
cp -R /source/Cargo.toml /source/crates /work/
run_check() {
  printf '\n$'
  printf ' %s' "$@"
  printf '\n'
  "$@"
  status=$?
  printf 'exit: %s\n' "$status"
}
run_check cargo fmt --check
run_check cargo check --workspace --all-targets
run_check cargo clippy --workspace --all-targets -- -D warnings
run_check cargo test --workspace
run_check cargo test -p memlink-protocol
run_check cargo build --workspace
```

| Baseline command | Exit | Relevant output |
| --- | ---: | --- |
| `cargo fmt --check` | 1 | `failed to resolve mod memory` at `crates/memlink-core/src/memory.rs`, plus protocol formatting differences |
| `cargo check --workspace --all-targets` | 101 | `missing documentation for a module` at `pub mod frame;` |
| `cargo clippy --workspace --all-targets -- -D warnings` | 101 | Missing module documentation and `clippy::manual_is_multiple_of` on alignment |
| `cargo test --workspace` | 101 | Missing protocol module documentation |
| `cargo test -p memlink-protocol` | 101 | Same documentation error, before any test ran |
| `cargo build --workspace` | 101 | Same documentation error |

The build fixes removed the missing module declarations and unused dependencies. They added the required docs, fixed the alignment lint, and formatted the code. Format, strict Clippy, tests, and build passed at `ae806545f2065918b0bd1c76d8e190d0983d63ee`.

For the final suite, open the feature worktree. The first fetch needs registry access. The verification container runs with `--network none`. The target directory and package cache are Docker volumes.

```powershell
$memlinkRepo = (Get-Location).Path
$memlinkImage = "memlink-audit-rust:1.100.1"
$memlinkRegistry = "type=volume,source=memlink-audit-registry,target=/usr/local/cargo/registry"
$memlinkTargetCache = "type=volume,source=memlink-audit-target,target=/target"

docker run --rm --cap-drop ALL --security-opt no-new-privileges `
  --mount "type=bind,source=$memlinkRepo,target=/source,readonly" `
  --mount "$memlinkRegistry" --workdir "/source" "$memlinkImage" `
  cargo fetch --locked --target x86_64-unknown-linux-gnu

$memlinkScript = @'
set -euo pipefail
cp -R /source/Cargo.toml /source/Cargo.lock /source/crates /work/
cargo fmt --check
cargo fmt --all -- --check
cargo check --workspace --all-targets
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --workspace
cargo check --locked -p memlink-protocol --no-default-features
bash -n /source/scripts/prove_loopback.sh
bash -n /source/crates/memlink-cli/src/docker_job.sh
bash /source/scripts/prove_loopback.sh "$CARGO_TARGET_DIR/debug/memlink"
cmp /source/Cargo.lock /work/Cargo.lock
'@
(($memlinkScript -replace "`r", "") + "`n# end") | docker run --rm -i `
  --cap-drop ALL --security-opt no-new-privileges --network none `
  --env CARGO_NET_OFFLINE=true --env CARGO_TERM_COLOR=never --env CARGO_TARGET_DIR=/target `
  --mount "type=bind,source=$memlinkRepo,target=/source,readonly" `
  --mount "$memlinkRegistry" --mount "$memlinkTargetCache" `
  --workdir "/work" "$memlinkImage" bash -s
```

All listed Cargo checks passed in this early proof. `cargo test --workspace` ran 9 protocol tests, 14 real TCP tests, and 2 Docker client tests with zero failures or ignored tests. The TCP tests cover good and maximum-size transfers, wrong bytes, invalid headers, oversized offsets, short or corrupt messages, a peer that stays silent, and bad acknowledgments.

Three new tests caught gaps in the old parser. A separate test changed a disposable copy to compare only the number of returned bytes. The wrong-readback test caught that bug. The committed client compares each byte.

### Recorded loopback results

| Run | Result | Example output |
| --- | --- | --- |
| Primary, debug CLI before Docker MVP | Pass | Protocol v2 at `127.0.0.1:33181`, heartbeat **100.936 µs**, **24 bytes** verified, EOF and Ctrl+C exit |
| Second host, release CLI before Docker MVP | Pass | Six bundle file checksums passed. All 23 tests passed. Protocol v2 at `127.0.0.1:45199`, heartbeat **59.500 µs**, **24 bytes** verified, EOF and Ctrl+C exit |
| Primary, final debug CLI | Pass | All 25 tests passed. Protocol v2 at `127.0.0.1:45371`, heartbeat **54.912 µs**, **24 bytes** verified, EOF and Ctrl+C exit, unsupported commands and non-loopback/oversize options refused |
| Second host, final release CLI | Pass | All six file checksums and 25 tests passed. Protocol v2 at `127.0.0.1:41135`, heartbeat **151.900 µs**, **24 bytes** verified, EOF and Ctrl+C exit, same refusals verified |

Each heartbeat is one sample on that setup. The TCP tests also verify a full 64 KiB transfer and safe rejection of unsupported versions, oversized messages, corrupt bytes, and short messages.

### Repeat the loopback proof over an authorized SSH connection

Build the release artifacts in the same no-network container. Use this Bash body and mount the local `target/ssh-proof` directory as `/out` with write access. Create that directory with `New-Item -ItemType Directory -Force -Path "target/ssh-proof"` first.

```bash
set -euo pipefail
export CARGO_BUILD_JOBS=2
cp -R /source/Cargo.toml /source/Cargo.lock /source/crates /work/
cargo build --locked --release --workspace
cargo test --locked --release --workspace --no-run 2> /tmp/memlink-test-build.log
cat /tmp/memlink-test-build.log
mapfile -t executables < <(sed -nE 's/^ *Executable .* \(([^)]+)\)$/\1/p' /tmp/memlink-test-build.log)
test "${#executables[@]}" -eq 4
mkdir /bundle
cp "$CARGO_TARGET_DIR/release/memlink" /source/scripts/prove_loopback.sh /bundle/
for path in "${executables[@]}"; do
  cp "$path" "/bundle/test-$(basename "$path")"
done
cd /bundle
sha256sum memlink prove_loopback.sh ./test-* > SHA256SUMS
tar -czf /out/memlink-proof.tar.gz memlink prove_loopback.sh SHA256SUMS ./test-*
sha256sum /out/memlink-proof.tar.gz
```

On the primary Windows machine, use Node to stream the binary archive without PowerShell text conversion. Set `$memlinkSshTarget` and `$memlinkSshIdentity` to the authorized target and existing key path. This invocation uses the second machine's existing Ubuntu WSL distribution and sudo Docker access. The receiver runs the archive entirely in a disposable Docker container.

```powershell
$memlinkSshTransfer = @'
const fs = require('node:fs');
const { spawn } = require('node:child_process');
const [archive, key, target] = process.argv.slice(2);
const command = 'wsl -d Ubuntu -e sudo -n docker run --rm -i --network none --cap-drop ALL --security-opt no-new-privileges --read-only --user 65532:65532 --memory 128m --cpus 1 --pids-limit 64 --tmpfs /proof:rw,exec,nosuid,nodev,size=32m,uid=65532,gid=65532 --tmpfs /tmp:rw,nosuid,nodev,size=8m,uid=65532,gid=65532 -w /proof debian:bookworm-slim bash -c "set -eu; uname -srmo; cat /etc/debian_version; tar -xzf -; sha256sum -c SHA256SUMS; for test in ./test-*; do $test; done; bash ./prove_loopback.sh ./memlink"';
const child = spawn('ssh', ['-T', '-o', 'BatchMode=yes', '-o', 'StrictHostKeyChecking=yes', '-o', 'ConnectTimeout=8', '-i', key, target, command], { stdio: ['pipe', 'inherit', 'inherit'], windowsHide: true });
const deadline = setTimeout(() => child.kill(), 90000);
child.on('error', console.error);
child.on('close', (code) => { clearTimeout(deadline); process.exitCode = code ?? 1; });
child.stdin.on('error', (error) => { if (error.code !== 'EPIPE') console.error(error); });
fs.createReadStream(archive).on('error', (error) => { console.error(error); child.kill(); }).pipe(child.stdin);
'@
$memlinkSshTransfer | node - "$(Join-Path (Get-Location).Path "target/ssh-proof/memlink-proof.tar.gz")" "$memlinkSshIdentity" "$memlinkSshTarget"
```

The second-host runtime image resolved to `debian@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e`. The archive tested before the Docker addition was 2,084,400 bytes with SHA-256 `03f6bde9eba04bc27fc5f98942539ece055daafb5bb3f8aac5e725e596145f05`. The final Linux release archive had SHA-256 `42781248f6f779877bff3f4f9e5bd4de234221d6bfea7955594c359aa8a0cf67`.

## SSH Docker batch-job proof

Docker built the x86-64 Windows client using MinGW. It used Windows OpenSSH to reach the authorized workstation. The worker launched Bash inside Ubuntu WSL, then ran a job through its existing Docker socket using noninteractive sudo. The image `debian:bookworm-slim` was already on the worker.

| Native invocation or observation | Result |
| --- | --- |
| `memlink.exe docker check` | Exit 0. `Docker 29.10.1 (linux/amd64)` |
| Job with arguments containing spaces, an apostrophe, and a dollar sign | Exit 0 with an exact argument echo |
| Inspection from inside that job | UID 65532, memory cap 134,217,728 bytes, CPU quota `100000 100000`, only the `lo` interface, effective capabilities zero |
| Job running `sh -c 'exit 37'` | Exit 37 returned to the Windows caller |
| Job running `sleep 25` with `--timeout-secs 2` | Exit 124. No job container remained |
| Job specifying a deliberately absent image | Docker reported “No such image” and returned 125 without an image pull |
| Interrupt a started five-second job by terminating the disposable local CLI and its SSH child | After ten seconds the remote daemon listed no container for its exact job label |

A read-only label check found zero leftover containers after success, a command error, a timeout, or a missing image. Windows initially rejected `NO_COLOR=1`; the CLI now prints plain text. Some attempts failed with `Wsl/Service/WSAETIMEDOUT` before Docker assigned a job ID. A later attempt worked with the same code and settings. MemLink reports startup errors so you can decide whether to run the job again.

### Build and run the Windows client

From the checkout root, build the Rust toolchain image from the [container setup](#reproduce-the-baseline-and-final-suite). Then build a Windows executable in Docker. The result is `target/windows/memlink.exe`.

```powershell
$memlinkRepo = (Get-Location).Path
$memlinkRegistry = "type=volume,source=memlink-audit-registry,target=/usr/local/cargo/registry"
$memlinkTargetCache = "type=volume,source=memlink-audit-target,target=/target"

$memlinkCrossDockerfile = @'
FROM memlink-audit-rust:1.100.1
RUN apt-get update && apt-get install -y --no-install-recommends gcc-mingw-w64-x86-64-posix && rustup target add x86_64-pc-windows-gnu
'@
($memlinkCrossDockerfile -replace "`r", "") | docker build --tag "memlink-audit-rust-windows:1.100.1" -

$memlinkOutput = Join-Path (Get-Location).Path "target/windows"
New-Item -ItemType Directory -Force -Path "$memlinkOutput" | Out-Null
$memlinkBuild = @'
set -eux
export CARGO_BUILD_JOBS=2
cp -R /source/Cargo.toml /source/Cargo.lock /source/crates /work/
cargo fetch --locked --target x86_64-pc-windows-gnu
cargo build --locked --release --target x86_64-pc-windows-gnu -p memlink-cli
cp "$CARGO_TARGET_DIR/x86_64-pc-windows-gnu/release/memlink.exe" "/out/memlink.exe"
sha256sum /out/memlink.exe
'@
(($memlinkBuild -replace "`r", "") + "`n# end") | docker run --rm -i `
  --cap-drop ALL --security-opt no-new-privileges --env CARGO_TARGET_DIR=/target `
  --mount "type=bind,source=$memlinkRepo,target=/source,readonly" `
  --mount "$memlinkRegistry" --mount "$memlinkTargetCache" `
  --mount "type=bind,source=$memlinkOutput,target=/out" --workdir "/work" `
  "memlink-audit-rust-windows:1.100.1" bash -s
```

The executable used for the Windows proof had SHA-256 `56481c0f67aa0c2cd824e68a567ec8d9ac7742d642ef94d6b671b641965424d9`. The following commands assume an already authorized target and preloaded image. For a native Linux workstation with access to its Docker socket, omit `--wsl` and `--sudo-docker`.

```powershell
$memlinkExe = Join-Path (Get-Location).Path "target/windows/memlink.exe"
$memlinkRemote = @("--ssh", "$memlinkSshTarget", "--wsl", "Ubuntu", "--sudo-docker")
$memlinkCaps = @("--cpus", "1", "--memory-mib", "128")
& "$memlinkExe" docker check @memlinkRemote
& "$memlinkExe" docker run @memlinkRemote @memlinkCaps --timeout-secs 15 "debian:bookworm-slim" "id" "-u"
& "$memlinkExe" docker run @memlinkRemote @memlinkCaps --timeout-secs 15 "debian:bookworm-slim" "sh" "-c" "exit 37"
& "$memlinkExe" docker run @memlinkRemote @memlinkCaps --timeout-secs 2 "debian:bookworm-slim" "sleep" "25"
& "$memlinkExe" docker run @memlinkRemote @memlinkCaps --timeout-secs 15 "memlink-proof-absent:20261207" "true"
```

Each command leaves its process code in `$LASTEXITCODE`. For cleanup verification, set `$memlinkJob` to the UUID-tagged ID printed for your job. On this WSL workstation the read-only check was:

```powershell
ssh -T -o BatchMode=yes -o StrictHostKeyChecking=yes -o ConnectTimeout=8 "$memlinkSshTarget" `
  "wsl -d Ubuntu -e sudo -n docker container ls -a --filter label=io.memlink.job=$memlinkJob --format {{.Names}}"
```

Each command runs one foreground job. It checks the SSH host key, sets a time limit, and uses a job label to clean up that container on failure. If Docker is unavailable, cleanup can be delayed and the outcome can stay unknown. Rootless Docker, other images, native Linux hosts, speed compared with plain SSH, and regular use still need testing.

## Limits of the proof

The memory test reads and writes a small block of RAM over a same-machine connection. Bytes last until the session ends, and other local processes can reach that test port. It passed inside local Docker and inside WSL on the second laptop. System swap, memory over LAN, RDMA, direct DMA, Thunderbolt performance, moving data between peers, durable storage, pairing, and mutual TLS remain unverified. [Feasibility study](FEASIBILITY.md) · [LAN benchmark](LAN_BENCHMARKS.md)

## Native job proof

MemLink starts one SSH session and checks the host key. It sends the command and file list, then uploads the files the worker asks for. Python 3.11 or later prepares a fresh directory and starts the program as the SSH user. Programs use their usual command line. The client separates normal output from errors, returns the exit code, and checks returned files by SHA-256 before saving them.

| Verification | Result |
| --- | --- |
| Rust format, all-target check, strict Clippy, workspace build and protocol no-std check | Passed |
| Workspace tests | 31 passed, zero failed or ignored |
| Compile and retrieve a native C executable over OpenSSH | Passed. The returned executable ran locally |
| Repeat the build with the input cache | Cold upload was 80 bytes for two files. Warm upload was zero bytes. Editing one tracked input uploaded that one file and reused the other |
| Run FFmpeg and fetch the result over the same launcher | Passed. `ffprobe` identified MPEG-4 video at 160×90 |
| Stage an explicit input for a third native tool | Passed. Local and remote SHA-256 output matched |
| Exit and deadline handling | The CLI returned 37 for a failed job and 124 for a command that exceeded the one-second deadline |
| Unsafe artifact path | A worker-created symlink pointing outside its workspace was refused. The destination stayed absent |

The successful jobs ran in a temporary Docker container. Its OpenSSH server listened only on `127.0.0.1`, with `--network none` and zero published ports. It ran commands as a non-root SSH user. The input cache cut uploads. The compiler still ran each time.

The secondary laptop's Windows SSH login responded, but its WSL service returned `Wsl/Service/WSAETIMEDOUT` before Python could start. A standalone SSH bootstrap reproduced it. The cross-built Windows client reported the same diagnostic when run from the primary laptop. Its SHA-256 was `f414d00920e3c7deeaafe353cfaba138dcdfae5d065898aef2506b1cdebf5ebb`. The successful compile and encode results above came from the isolated SSH worker.

### Reproduce the native SSH proof

Build the disposable test image on the primary machine. Use the source and cache mounts from the [verification wrapper](#reproduce-the-baseline-and-final-suite). Substitute this image and remove `--cap-drop ALL` for the isolated SSH server, which needs the default Docker capabilities to switch to the test account. Keep `--network none` and the lack of port forwarding.

```powershell
$memlinkLabDockerfile = @'
FROM memlink-audit-rust:1.100.1
RUN apt-get update && apt-get install -y --no-install-recommends openssh-server ffmpeg
'@
($memlinkLabDockerfile -replace "`r", "") | docker build --tag "memlink-native-ssh-proof:1.100.1" -
```

```bash
cp -R /source/Cargo.toml /source/Cargo.lock /source/crates /work/
cargo fmt --all -- --check
cargo check --locked --workspace --all-targets
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
cargo build --locked --workspace
cargo check --locked -p memlink-protocol --no-default-features
bash /source/scripts/prove_loopback.sh "$CARGO_TARGET_DIR/debug/memlink"
bash /source/scripts/prove_native_ssh.sh "$CARGO_TARGET_DIR/debug/memlink"
```

For a real workstation, use an authorized SSH alias and invoke:

```sh
memlink run --on builder@workstation -- python3 --version
memlink run --on builder@workstation --workspace . --cache -- cargo test
```

Use `--wsl Ubuntu` for the Windows SSH host with Ubuntu WSL. Commands run in the worker's normal account with no containers or CPU and memory caps. The launcher transfers up to 512 MiB of inputs and 512 MiB of requested results per job, with at most 4,096 files in either list. The optional private cache stores up to 512 MiB or 4,096 file blobs in `$XDG_CACHE_HOME/memlink/inputs-v1` or `~/.cache/memlink/inputs-v1` and stops adding blobs at the limit. It leaves existing cached inputs in place. The command deadline applies to the worker process and its process group. Native runs are foreground batch jobs with a closed stdin. Whole-system memory pooling and graphical app control are outside this workflow.

## Resource-aware workload proof

The starting revision was `be9629d2b563c552e1098db102a8f504d5a8a0f6`, the merge of PR #1. The new tests ran on Windows 11 with Docker Desktop's Linux engine 29.10.1, Rust 1.100.1 in a Debian container, Python 3.11.2, OpenSSH, FFmpeg and an NVIDIA GeForce RTX 3050 Laptop GPU with 4,096 MiB of VRAM. The SSH proof used a non-root test account inside the disposable container. The SSH listener was on IPv4 loopback with no published port and the container used `--network none`.

| Check | Observed result |
| --- | --- |
| Workspace format, all-target check, strict Clippy, tests and build | Passed, including the protocol no-default-features check. 32 Rust tests passed with zero failed or ignored |
| Windows client | Cross-built the x86-64 release in Docker and ran `memlink.exe --version` and `worker --help` on Windows. SHA-256 `321c158259cb21f56c5e1b2e32afe84ba6c354976dc9def4e718c4f28df4f3b8` |
| Worker inspection in a fractional CPU container | `--cpus 0.5 --memory 128m` reported 0.5 CPU and 118 MiB available at inspection |
| Worker routing and host-key verification | An unpinned host was rejected. The next worker ran the command as the SSH test user. A started command's exit status was preserved |
| CPU and RAM workload through SSH | Two processes produced the expected PBKDF2 digests. The 1 GiB run touched and verified 1,024 MiB with 1,067,392 KiB resident. The client took 5.522 s end to end and the worker measured 4.296 s inside the job |
| CPU, RAM and GPU preflight refusals | Requests above available CPU and RAM or for an absent GPU failed before sending input bytes or executing a command |
| C compilation, staged cache and FFmpeg | Executable artifact ran. Uploads were 80 bytes cold, zero warm and 94 after editing one input. `ffprobe` identified the encoded MPEG-4 video at 160 by 90 |
| CUDA inference through SSH | The CUDA driver saw exactly one selected device. The worker allocated GPU buffers, launched a PTX kernel and returned 128 linear-model scores matching the CPU reference. Driver API version 13030 |
| NVIDIA video encode through `run --local` | FFmpeg used `h264_nvenc` on the RTX 3050. `ffprobe` reported `h264,1920,1080,90` for the returned artifact |
| Offline language-model inference through SSH | llama.cpp b6500 ran TinyStories 15M Q4_0 on the worker CPU and returned a generated continuation. The harness staged a 19,077,344-byte GGUF with a verified upstream SHA-256 |
| Timeout and memory protocol regression | A job exit of 37 and timeout of 124 were preserved. The memory prototype completed handshake, heartbeat and verified its 24-byte readback |

The CUDA test runs a small fixed model on the GPU and compares its answers with the CPU version. These results describe one local setup. Large-model fit and sustained GPU speed still need their own tests. [Separate two-laptop measurements](LAN_BENCHMARKS.md)

### Reproduce the checks

Use the containerized Rust verification commands in the preceding section. Run the updated SSH harness using the prebuilt local proof image and target volume as shown here. The default harness runs CPU, RAM and video tests. Supplying `--gpu` requires usable CUDA hardware and fails if the CUDA check cannot run.

```powershell
$source = (Get-Location).Path
docker run --rm --network none --cpus 2 --memory 512m `
  --mount "type=bind,source=$source,target=/source,readonly" `
  -v "memlink-audit-target:/target:ro" "memlink-native-ssh-proof:1.100.1" `
  bash "/source/scripts/prove_native_ssh.sh" "/target/debug/memlink"

docker run --rm --network none --cpus 0.5 --memory 128m --cap-drop ALL `
  --security-opt no-new-privileges -v "memlink-audit-target:/target:ro" `
  "memlink-native-ssh-proof:1.100.1" "/target/debug/memlink" worker --local

docker run --rm --network none --gpus all --cpus 2 --memory 512m `
  --mount "type=bind,source=$source,target=/source,readonly" `
  -v "memlink-audit-target:/target:ro" "memlink-native-ssh-proof:1.100.1" `
  bash "/source/scripts/prove_native_ssh.sh" "/target/debug/memlink" --gpu
```

The GitHub workflow builds `scripts/Dockerfile.proof` and runs the CPU-only proofs after the Rust checks. Run the GPU test on a local NVIDIA worker. The worker checks which CPUs it can use, its visible Linux resource limits, and `MemAvailable`. It reads free GPU memory from `nvidia-smi`. That number can change before the job starts, and the program must support CUDA. [Linux cgroup v2](https://docs.kernel.org/admin-guide/cgroup-v2.html) · [CUDA device visibility](https://docs.nvidia.com/cuda/cuda-programming-guide/05-appendices/environment-variables.html) · [Docker Desktop GPU support](https://docs.docker.com/desktop/features/gpu/)

### Reproduce the 1 GiB and language-model run

Download the public CPU runtime and model into the ignored target directory. The Docker run itself uses loopback SSH, with network access disabled. See the [llama.cpp release](https://github.com/ggml-org/llama.cpp/releases/tag/b6500) and the [pinned TinyStories GGUF repository](https://huggingface.co/ggml-org-dev/stories15M/tree/7ab42450e893fb3e3e2831676418ebf062aa5be6) for the fixtures.

```powershell
$root = (Get-Location).Path
$assets = Join-Path "$root" "target/llm-proof/assets"
$models = Join-Path "$root" "target/llm-proof/model"
New-Item -ItemType Directory -Force -Path "$assets", "$models" | Out-Null
$archive = Join-Path "$assets" "llama-b6500-bin-ubuntu-x64.zip"
$model = Join-Path "$models" "stories15M-q4_0.gguf"
Invoke-WebRequest -UseBasicParsing -Uri "https://github.com/ggml-org/llama.cpp/releases/download/b6500/llama-b6500-bin-ubuntu-x64.zip" -OutFile "$archive"
if ((Get-FileHash -LiteralPath "$archive").Hash -ine "716803084e565fe779bc2d01ea576c418be141f8fabac97509bc6d7c3cd786b2") { throw "Runtime SHA-256 mismatch" }
Expand-Archive -LiteralPath "$archive" -DestinationPath "$assets" -Force
Invoke-WebRequest -UseBasicParsing -Uri "https://huggingface.co/ggml-org-dev/stories15M/resolve/7ab42450e893fb3e3e2831676418ebf062aa5be6/stories15M-q4_0.gguf" -OutFile "$model"
if ((Get-FileHash -LiteralPath "$model").Hash -ine "66967fbece6dbe97886593fdbb73589584927e29119ec31f08090732d1861739") { throw "Model SHA-256 mismatch" }
docker run --rm --network none --gpus all --cpus 2 --memory 2g `
  --mount "type=bind,source=$root,target=/source,readonly" `
  --mount "type=bind,source=$root/target/llm-proof,target=/llm,readonly" `
  -v "memlink-audit-target:/target:ro" `
  -e "MEMLINK_PROOF_RAM_MIB=1024" `
  -e "MEMLINK_LLAMA_EXECUTABLE=/llm/assets/build/bin/llama-cli" `
  -e "MEMLINK_LLAMA_MODEL=/llm/model/stories15M-q4_0.gguf" `
  "memlink-native-ssh-proof:1.100.1" bash "/source/scripts/prove_native_ssh.sh" "/target/debug/memlink" --gpu
```

For the standalone hardware encode, run the following inside the same proof image using `--gpus all -e NVIDIA_DRIVER_CAPABILITIES=compute,utility,video --network none` and the compiled target volume. The encoder selection is explicit and the check fails if NVENC is unavailable.

```bash
/target/debug/memlink run --local --gpu auto --min-vram-mib 256 --timeout-secs 45 \
  --output clip.mp4 --out-dir /tmp/encoded -- ffmpeg -hide_banner -loglevel error \
  -f lavfi -i testsrc2=size=1920x1080:rate=30 -t 3 -an -c:v h264_nvenc -preset p4 clip.mp4
ffprobe -v error -select_streams v:0 -show_entries stream=codec_name,width,height,nb_frames \
  -of csv=p=0 /tmp/encoded/clip.mp4
```

### Second laptop

On December 8, 2026, the authorized SSH attempt timed out before authentication. On December 14, SSH and Ubuntu WSL 2 were available. Native CPU and RAM jobs, verified file transfers, a CUDA fixture, a Docker job and the peer's loopback memory proof completed. The [LAN benchmark](LAN_BENCHMARKS.md) records the environment, measured results and commands.

```powershell
ssh -o BatchMode=yes -o ConnectTimeout=5 -o StrictHostKeyChecking=yes -T "builder@workstation" hostname
ssh -o BatchMode=yes -o ConnectTimeout=5 -o StrictHostKeyChecking=yes -T "builder@workstation" "wsl -d Ubuntu -e python3 --version"
memlink worker --on "builder@workstation" --wsl "Ubuntu"
```

Interactive apps, OS paging, multi-GPU placement and production isolation remain open.

## GPU vendor checks

MemLink uses Linux's CPU affinity and resource limits to check CPU capacity. The two physical machines used Intel i5-11400H and i7-6500U CPUs. An AMD CPU run needs an AMD worker.

| Path | Evidence |
| --- | --- |
| AMD ROCm and Intel Level Zero worker checks | Automated fixtures accepted GPU reports in the vendor tool formats. They rejected a CPU-only ROCm report, unsuitable Intel reports, and requests for a free-VRAM limit on these backends. The fixtures exercise worker admission. |
| Intel UHD Graphics on Windows | FFmpeg selected the Intel D3D11 adapter `8086:9a68` and used Quick Sync to encode 30 H.264 frames at 320×192. FFprobe confirmed all 30 frames. This ran directly on Windows. |
| NVIDIA CUDA through MemLink | The existing SSH CUDA proof matched all 128 scores against the CPU reference on the local RTX 3050 and the remote 940MX. The local proof also ran its two-process CPU and 128 MiB RAM job. |
| Worker with missing GPU runtimes | The Lenovo's Ubuntu WSL worker reported `rocminfo` and `sycl-ls` unavailable. Both AMD and Intel requests returned exit code 1 before executing the command. Real ROCm and Level Zero job tests need workers with those runtimes and supported GPUs. |

The Intel Quick Sync run succeeded with system-memory input after an explicit hardware-frame upload failed. To reproduce on a Windows machine with an Intel GPU and FFmpeg with Quick Sync support, use:

```powershell
ffmpeg -hide_banner -loglevel verbose -nostdin -n `
  -init_hw_device "d3d11va=igd:,vendor_id=0x8086" -init_hw_device "qsv=qs@igd" -filter_hw_device "qs" `
  -f lavfi -i "testsrc2=size=320x192:rate=30" -frames:v 30 -vf "format=nv12" `
  -c:v h264_qsv -preset faster "intel-proof.mp4"
ffprobe -v error -select_streams "v:0" -show_entries "stream=codec_name,width,height,nb_frames" `
  -of "csv=p=0" "intel-proof.mp4"
```

The worker needs the runtime its program uses. [AMD rocminfo](https://rocm.docs.amd.com/projects/rocminfo/en/latest/how-to/use-rocminfo.html) · [Intel device selection](https://www.intel.com/content/www/us/en/docs/oneapi/programming-guide/2025-0/device-selection.html) · [Intel GPU support in WSL](https://www.intel.com/content/www/us/en/docs/oneapi-toolkit/installation-guide-linux/latest/configure-wsl-2-for-gpu.html)

## Historical performance targets

The original idea described these targets without measurements. They remain unverified.

| Original target | Status |
| --- | --- |
| Setup under 60 seconds | Unverified |
| Clean `ripgrep` release build from 68.2 s to 11.4 s, about 6× | Unverified |
| 14 Docker services healthy with 48 GB paged | Unverified |
| 120 µs local swap versus 84 µs remote page faults | Unverified |
| 2.1 GB/s local versus 4.8 GB/s remote paging throughput | Unverified |
| 81 µs link RTT with ±8 µs jitter over Thunderbolt 4 | Unverified |
