# Local and LAN job benchmarks

We ran the same jobs on this laptop and a second laptop on the local network. All 40 jobs passed on December 14, 2026. For these short jobs, local execution was faster each time.

For a repeated job with real files, see the [release packaging benchmark](PACKAGING_BENCHMARK.md).

## Results

![Median job times for local Docker and the second laptop over SSH. The 8 MiB round trip took 0.453 seconds locally and 5.198 seconds over SSH.](assets/lan-job-times.svg)

Each bar shows the **median**, the middle time after sorting five runs. The table also shows the fastest and slowest run in seconds.

| Job | Local median (min–max) | LAN SSH median (min–max) |
| --- | ---: | ---: |
| No-op | 0.138 (0.129–0.343) | 0.908 (0.807–1.167) |
| Copy 1 MiB each way | 0.226 (0.208–0.307) | 1.360 (1.189–2.231) |
| Copy 8 MiB each way | 0.453 (0.452–0.817) | 5.198 (4.632–12.492) |
| Two CPU processes and 128 MiB of RAM | 0.388 (0.336–0.760) | 1.784 (1.506–2.452) |

On the 8 MiB LAN job, 8 MiB went to the worker and 8 MiB came back. The median time works out to 3.08 MiB of file data per second for the whole job. Two runs took 11.736 s and 12.492 s. Inside the worker, the middle copy time was 6.4 ms. The CPU job itself took 163 ms locally and 479 ms on the second laptop at the median. [All 40 samples](benchmarks/2026-12-14-lan.csv)

The timer included starting the client, opening the connection, sending files, running the command, checking the returned bytes, and saving result files. A separate test started five fresh SSH sessions that ran `hostname`. They took 737–1,306 ms, with a median of 890 ms for login and the command together. Eight pings timed out, so the raw network round-trip time is unknown.

## Test setup

Both release binaries came from commit `05aed775a600334873d072bcd9e55fdc4c5d5ef7` and were built in Docker with Rust 1.100.1.

| Route | What ran |
| --- | --- |
| Local Docker | The Windows 11 laptop started the Linux client in a Docker Desktop container on the same machine. The container had 2 CPUs, 512 MiB of memory, and no external network with `--network none`. |
| Second laptop over SSH | The Windows client reached a Lenovo IdeaPad on the local network. The worker ran in Ubuntu WSL 2 with Python 3.14.4. It reported four logical CPUs and about 960 MiB of available RAM before the test. |

### Other hardware checks

| Check | Observed result |
| --- | --- |
| Peer CUDA fixture | GeForce 940MX with 4 GiB reported VRAM, CUDA driver API 11040. All 128 scores matched the CPU reference. The fixture took 2.281 s and the complete LAN job took 3.542 s once. |
| Peer Docker job | Docker 29.10.1, Linux amd64. A preloaded Debian image ran with 1 CPU and 128 MiB limits and returned UID 65532 and exit 0 in 4.711 s once. |
| Memory protocol on each laptop | The final full proof verified 24 bytes, graceful shutdown and refusal cases on both laptops. A single heartbeat took 59.833 µs in the local Docker container and 94.800 µs inside the peer's WSL namespace. |
| Local Docker SSH and CUDA | The native SSH proof passed with the RTX 3050, 128 matching CUDA scores, verified artifact return, cache reuse, host-key refusal and fallback, and deadline handling. |

The second laptop's `timeout` program (uutils 0.10.0) returned 137 when it tried to stop the idle memory host through a process group. Running it in foreground mode sent the interrupt straight to the host, which exited cleanly with code 0. Both full proofs passed with that change.

## Reproduce

Use Windows PowerShell, an OpenSSH target with a trusted host key and working noninteractive login, and Python 3.11 or later on the worker. Run from this worktree. Follow the proof instructions to [build the Windows client](E2E_PROOF.md#build-and-run-the-windows-client) and [prepare the local proof image](E2E_PROOF.md#reproduce-the-native-ssh-proof).

Build the matching Linux release binary into the existing target volume. This command uses a seeded registry cache. See the [container setup](E2E_PROOF.md#reproduce-the-baseline-and-final-suite) for the initial Cargo fetch.

```powershell
$source = (Get-Location).Path
docker run --rm --network none --cap-drop ALL --security-opt no-new-privileges `
  --mount "type=bind,source=$source,target=/source,readonly" `
  -v "memlink-audit-registry:/usr/local/cargo/registry" -v "memlink-audit-target:/target" `
  -e CARGO_TARGET_DIR=/target -e CARGO_NET_OFFLINE=true "memlink-audit-rust:1.100.1" `
  bash -c 'mkdir /work && cp -a /source/Cargo.toml /source/Cargo.lock /source/crates /work/ && cd /work && cargo build --locked --release --package memlink-cli'

$client = (Resolve-Path -LiteralPath "target/windows/memlink.exe").Path
$peer = "builder@workstation"
& "$client" worker --on "$peer" --wsl "Ubuntu"
& "scripts/bench_workers.ps1" -Client "$client" -Peer "$peer" -Wsl "Ubuntu" -Samples 5
```

The script takes turns starting with each worker. Jobs run one at a time with caching off. For each copy, the script checks file size, SHA-256 (a fingerprint of the bytes), and which worker ran it. The CPU job checks two PBKDF2 results, touches 128 MiB, and checks how much RAM the process used. The timer stops before these separate script checks. New samples go in `target/memlink-bench-*/samples.csv`.

Run the separate CUDA and Docker checks only on a worker where the necessary driver and Docker image are already available. The Docker invocation used the peer's existing `--sudo-docker` access and an isolated container.

```powershell
& "$client" run --on "$peer" --wsl "Ubuntu" --gpu auto --min-vram-mib 128 --timeout-secs 25 `
  --input "scripts/prove_cuda.py" --output "cuda.json" --out-dir "target/lan-cuda" `
  -- python3 "scripts/prove_cuda.py"
& "$client" docker check --ssh "$peer" --wsl "Ubuntu" --sudo-docker
& "$client" docker run --ssh "$peer" --wsl "Ubuntu" --sudo-docker --cpus 1 --memory-mib 128 `
  --timeout-secs 20 "debian:bookworm-slim" id -u
```

The peer loopback test uses the Linux binary built above. The SSH job runs both protocol processes inside WSL and publishes no port.

```powershell
$lab = Join-Path "$source" "target/lan-loopback"
New-Item -ItemType Directory -Force -Path "$lab" | Out-Null
docker run --rm --network none --cap-drop ALL --security-opt no-new-privileges `
  --mount "type=bind,source=$lab,target=/proof" -v "memlink-audit-target:/target:ro" `
  "memlink-native-ssh-proof:1.100.1" cp "/target/release/memlink" "/proof/memlink-linux"
$proof = [IO.File]::ReadAllText((Join-Path "$source" "scripts/prove_loopback.sh"))
[IO.File]::WriteAllText((Join-Path "$lab" "prove_loopback.sh"), $proof.Replace("`r", ""))
Push-Location -LiteralPath "$lab"
try {
  & "$client" run --on "$peer" --wsl "Ubuntu" --timeout-secs 20 `
    --input "memlink-linux" --input "prove_loopback.sh" `
    -- bash -c 'chmod u+x memlink-linux && bash prove_loopback.sh ./memlink-linux'
} finally {
  Pop-Location
}
```

## What the results support

The second laptop gives you its own CPU, RAM, and GPU for a job. Sending a series of commands together or keeping large inputs on the worker can cut repeated startup and uploads. Try a real build or video job both locally and over plain SSH to see how much time the workflow saves.

Each command used one worker. Repeating `--on` lets MemLink try workers in order before the job starts. These runs cover short jobs on this pair. Busy workers, shared RAM, system paging, Thunderbolt, and sustained GPU speed need different tests. Five runs per job are enough to show what happened in this session. We would need more runs to estimate how often delays happen.
