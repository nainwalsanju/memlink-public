# MemLink quickstart

Run one small command before sending a larger job. You need a copy of MemLink on your laptop and a worker you can already reach through SSH.

```mermaid
flowchart TD
    build["Build the MemLink client"]
    connect["Check the worker with memlink worker"]
    run["Run Python on the worker"]
    result["See the worker's Python version on your laptop"]
    build --> connect --> run --> result
```

## Build the client

Build the client for your laptop. On Windows, use the Docker build and replace `memlink` in the examples with `& "target/windows/memlink.exe"` from the checkout root. [Windows build](E2E_PROOF.md#build-and-run-the-windows-client) · [Linux release build](LAN_BENCHMARKS.md#reproduce)

## Run your first job

1. Install the tools you want on a trusted Linux workstation or in its Linux WSL distribution. The native worker uses Python 3.11 or later.
2. Use an existing OpenSSH alias or `user@host` with a trusted host key and working noninteractive authentication.
3. Inspect the worker and run one command through MemLink. Add `--wsl Ubuntu` to both commands if the worker connects through Windows OpenSSH and runs inside Ubuntu WSL. Use `--local` in place of `--on builder@workstation` to run on the same Linux machine.

```sh
memlink worker --on builder@workstation
memlink run --on builder@workstation -- python3 --version
```

Replace `builder@workstation` with your own SSH target. The second command prints the worker's Python version. Once that succeeds, try a job that uses files from your laptop.

With a Git workspace and Cargo installed on the worker, run this from the workspace root on the client:

```sh
memlink run --on builder@workstation --workspace . --cache -- cargo test
```

## Repeat work

```sh
memlink run --on builder@workstation --workspace . --cache --repeat 3 -- cargo test
```

`--repeat 3` runs the same command three times, one after another. It opens one worker session, sends the inputs once, and uses the same temporary folder for all runs. All runs share `--timeout-secs` and can see files created by earlier runs. The first failure stops the sequence and returns that run's exit code. A timeout returns code 124. Files requested with `--output` are returned only after the whole sequence succeeds.

Use `--cache` to reuse unchanged input files on later jobs. Keep multi-gigabyte footage or model files in a folder on the worker and pass their paths to the program. For different commands in one job, send and run a script with `--input jobs.sh -- bash -e jobs.sh`. [Packaging measurements](PACKAGING_BENCHMARK.md)

## Send inputs and get results

```sh
memlink run --on builder@workstation --input clip.mov --output export.mp4 --out-dir results \
  -- ffmpeg -i clip.mov export.mp4
```

`--workspace` sends tracked regular files from the root of a Git checkout. It skips `.secrets`, `.env`, and `.env.*` except `.example` files. Use `--input` for extra files. Use a new directory for `--out-dir`. Input and output file data are limited to 512 MiB each per job. Native commands run with the SSH account's usual permissions. [Native job proof](E2E_PROOF.md#native-job-proof)

## Choose worker resources

Repeat `--on` to list workers in the order MemLink should try them. Linux reports CPU capacity and available RAM through the same interfaces on Intel and AMD CPUs. `--min-cpus` and `--min-ram-mib` check a snapshot of those resources before the job starts. The check reserves no capacity.

```sh
memlink run --on builder@workstation --gpu auto --min-vram-mib 2048 -- python3 /opt/models/infer.py
```

| Option | Worker check |
| --- | --- |
| `--gpu auto` or `--gpu GPU-…` | Selects a CUDA GPU with `nvidia-smi` and sets `CUDA_VISIBLE_DEVICES`. Use the full UUID from `memlink worker` to pick a device. `--min-vram-mib` applies to this path. |
| `--gpu amd` | Requires a ROCm GPU reported by `rocminfo`. |
| `--gpu intel` | Requires an Intel Level Zero GPU reported by `sycl-ls`. |

AMD and Intel checks pick an eligible worker. The program chooses a device using its normal runtime, options, and environment. Run `memlink worker` to see each probe result. With no `--gpu` flag, a program uses its own hardware settings. [Vendor test evidence](E2E_PROOF.md#gpu-vendor-checks)

## Run a Docker job

```sh
memlink docker check --ssh builder@workstation
memlink docker run --ssh builder@workstation --cpus 1 --memory-mib 512 \
  --timeout-secs 30 debian:bookworm-slim printf '%s\n' 'hello from the workstation'
```

The worker needs Bash, GNU `timeout`, an accessible Docker daemon, and the image already present. Use `--wsl Ubuntu` when Docker runs in WSL. MemLink can use a rootless daemon when available. Use `--sudo-docker` only with existing passwordless Docker permissions on the trusted worker. Container jobs run as user and group 65532 with a read-only filesystem, writable `/tmp`, and no published ports. [Docker job proof](E2E_PROOF.md#ssh-docker-batch-job-proof)

## Try the memory proof

On one machine, run these in separate terminals:

```sh
memlink host --bind 127.0.0.1:8443
memlink join 127.0.0.1:8443
```

The client checks the protocol version, times a heartbeat, and compares 24 bytes it writes and reads back. The host releases its temporary memory after a clean disconnect or Ctrl+C. [Loopback proof](E2E_PROOF.md#recorded-loopback-results)

The legacy configuration, systemd unit and chaos scripts describe experiments. They are outside the proof and can change host networking or operate on remote services.
