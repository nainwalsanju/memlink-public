# Pack a release over the local network

We used gzip to package real Windows and Linux MemLink binaries. One `memlink run --repeat 3` job took **1.757 s** at the median. Three separate warm runs took **3.533 s** in total. The three-run job returned one archive, and the separate jobs returned three.

```mermaid
flowchart TD
    stage["Start one SSH session and stage the inputs"]
    run["Run the same command three times on the worker"]
    result["Return the last archive after all three runs succeed"]
    stage --> run --> result
```

## Results

The test ran December 14, 2026, using the Windows client built from `af141fc62f75930520afb0ffd3a9e72ce81c5607`. The same laptop ran local jobs inside Docker with 2 CPUs and 512 MiB of RAM. LAN jobs used OpenSSH to the Lenovo worker in Ubuntu WSL 2. Local gzip was 1.12 and the worker used 1.14. Each route used the same 2,703,872-byte input and produced the same 1,272,294-byte archive.

| Route | Commands per session | Samples | Whole session time in seconds, median (range) |
| --- | ---: | ---: | ---: |
| Local Docker | 1 | 3 | 0.270 (0.269–0.278) |
| Plain SSH, input ready, return archive | 1 | 3 | 1.032 (0.959–1.143) |
| MemLink, warm cache, return archive | 1 | 3 | 1.126 (1.113–1.294) |
| Plain SSH, input ready, return last archive | 3 | 3 | 1.457 (1.416–1.572) |
| MemLink `--repeat 3`, warm cache, return last archive | 3 | 3 | 1.757 (1.480–1.789) |
| Plain SSH, keep archive on worker and return its checksum | 1 | 3 | 0.807 (0.748–0.902) |
| MemLink, cold cache, upload and return archive | 1 | 1 | 1.944 |
| Plain SSH, keep last archive on worker and return checksums | 3 | 1 | 1.235 |

The 20 sessions ran 34 compression commands. The test checked each downloaded archive by unpacking it and comparing its SHA-256 fingerprint to the input. For jobs that kept the result on the worker, it compared the reported archive checksum to a verified download. [All 20 samples](benchmarks/2026-12-14-packaging-batch.csv)

Two separate LAN checks used the same Windows client. A command that deliberately failed on run two printed only `1` and `2` and returned exit code 37. A one-second deadline for three 0.7-second runs returned 124.

Warm MemLink jobs uploaded zero input file bytes. The plain SSH routes sent the input once in a separate 0.779 s setup step. The timer includes starting the session, running gzip, and saving returned files when applicable. SSH protocol bytes and the one-time plain SSH upload are outside the per-run file counts. Times measure the whole job path on this pair of machines.

In the previous test, MemLink's warm single-job median was 1.213 s. Three separate SSH jobs that kept the result on the worker took 2.639 s total. A single SSH session doing those three commands took 1.206 s. The previous test used the original client and a different bundle. [Previous raw samples](benchmarks/2026-12-14-packaging-baseline.csv)

## Reproduce

Use Windows PowerShell, Node.js, Docker, and an existing SSH connection to a Windows worker running Ubuntu WSL. The worker needs Python 3.11 or later and gzip. Prepare the [proof image](E2E_PROOF.md#reproduce-the-native-ssh-proof), the [Windows release client](E2E_PROOF.md#build-and-run-the-windows-client) with `--repeat`, and the [Linux release binary](LAN_BENCHMARKS.md#reproduce).

```powershell
$source = (Get-Location).Path
$fixture = Join-Path "$source" "target/packaging-fixture"
New-Item -ItemType Directory -Force -Path "$fixture" | Out-Null
docker run --rm --network none --cap-drop ALL --security-opt no-new-privileges `
  --mount "type=bind,source=$fixture,target=/out" -v "memlink-audit-target:/target:ro" `
  "memlink-native-ssh-proof:1.100.1" cp "/target/release/memlink" "/out/memlink-linux"

$client = (Resolve-Path -LiteralPath "target/windows/memlink.exe").Path
$linux = Join-Path "$fixture" "memlink-linux"
node "scripts/bench_packaging.cjs" "builder@workstation" "$client" "$linux"
```

The script saves its samples and verified archives under `target/network-packaging-proof/`. It removes its temporary SSH workspace and stops its local container. MemLink can retain the test input in its normal worker cache. The recorded Windows client SHA-256 was `dd9ff90f9dcb968b16463721fe3fa5e803aacc6e8fa3dc1f0e32c83b833f0423`. The Linux fixture SHA-256 was `935b7c51190ce61224dacade33280736f5bef1234a60ae1ffbb0dcc28b43b53a`.

Use `--repeat` when the same work can run in one folder and you only need the final files. Run separate jobs when each command needs its own folder or its own downloaded result.
