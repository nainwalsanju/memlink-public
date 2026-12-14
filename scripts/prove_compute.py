"""Exercise two CPU processes and touch a bounded RAM allocation in a worker job."""

import argparse
from concurrent.futures import ProcessPoolExecutor
import getpass
import hashlib
import json
import os
from pathlib import Path
import time


def derive(password):
    return os.getpid(), hashlib.pbkdf2_hmac("sha256", password, b"memlink-proof", 250_000).hex()


def main():
    arguments = argparse.ArgumentParser()
    arguments.add_argument("--ram-mib", type=int, default=128)
    args = arguments.parse_args()
    if not 1 <= args.ram_mib <= 2048:
        arguments.error("--ram-mib must be between 1 and 2048")
    started = time.monotonic()
    with ProcessPoolExecutor(max_workers=2) as pool:
        results = list(pool.map(derive, (b"first workload", b"second workload")))
    workers = len({pid for pid, _ in results})
    assert workers == 2, "both CPU tasks must run in separate processes"

    size = args.ram_mib * 1024 * 1024
    pages = bytearray(size)
    page_size = os.sysconf("SC_PAGE_SIZE")
    pages[::page_size] = b"\xa5" * (size // page_size)
    assert sum(pages[::page_size]) == 0xA5 * (size // page_size)
    rss_kib = next(
        int(line.split()[1])
        for line in Path("/proc/self/status").read_text().splitlines()
        if line.startswith("VmRSS:")
    )
    assert rss_kib >= size // 1024, "allocation was not resident"
    result = {
        "worker_user": getpass.getuser(),
        "cpu_processes": workers,
        "digests": [digest for _, digest in results],
        "touched_mib": size // (1024 * 1024),
        "rss_kib": rss_kib,
        "elapsed_ms": round((time.monotonic() - started) * 1000),
    }
    Path("compute.json").write_text(json.dumps(result) + "\n")


if __name__ == "__main__":
    main()
