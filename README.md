<img src="docs/assets/memlink-logo.png" width="88" height="88" alt="">

# MemLink

Run a command on a trusted second computer over SSH. It does the work with its CPU, RAM, and compatible GPU. Your laptop gets the logs and the files you choose.

[Quickstart](docs/QUICKSTART.md) · [Packaging benchmark](docs/PACKAGING_BENCHMARK.md) · [End-to-end proof](docs/E2E_PROOF.md)

```mermaid
flowchart TD
    laptop["Your laptop sends a command and inputs"]
    worker["The workstation does the work"]
    laptop -->|"SSH"| worker
    worker -->|"Logs and chosen results"| laptop
```

## Try it

```sh
memlink worker --on builder@workstation
memlink run --on builder@workstation -- python3 --version
```

Use a trusted SSH target that works without prompts and has Python 3.11 or newer. For a Windows SSH worker, add `--wsl Ubuntu` to run in Ubuntu. [Build and setup](docs/QUICKSTART.md)

## Repeat a job in one connection

With Cargo on the worker, run this from your project:

```sh
memlink run --on builder@workstation --workspace . --cache --repeat 3 -- cargo test
```

MemLink stages the inputs once. All three runs share the same work folder and time limit. A failed run stops the job. Selected files come back after all runs succeed. `--cache` can skip identical uploads on later jobs. [More examples](docs/QUICKSTART.md#repeat-work)

In the LAN packaging test, three separate warm runs took 3.533 s total. One three-run job took 1.757 s at the median and returned the last archive. [Measured results](docs/PACKAGING_BENCHMARK.md)

## What works today

- Run native Linux commands and [Docker jobs](docs/QUICKSTART.md#run-a-docker-job) on one trusted worker.
- Check CPU and RAM, select an NVIDIA GPU, or require an [AMD or Intel GPU runtime](docs/QUICKSTART.md#choose-worker-resources).
- Run a small [memory read and write test](docs/QUICKSTART.md#try-the-memory-proof) on one machine.

System RAM pooling, network swap, Thunderbolt paging, and distributed build scheduling remain research. The original performance figures are unverified targets. [Feasibility](docs/FEASIBILITY.md) · [Original targets](docs/E2E_PROOF.md#historical-performance-targets)

## License

MemLink is available under either the [MIT License](LICENSE-MIT) or the [Apache License 2.0](LICENSE-APACHE), at your option.
