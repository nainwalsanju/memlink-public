"""Run one job for the local caller or an authenticated SSH user."""

import csv
import fcntl
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import selectors
import shutil
import signal
import struct
import subprocess
import sys
import tempfile
import time


INPUT = sys.stdin.buffer
OUTPUT = sys.stdout.buffer
CHUNK = 64 * 1024
MAX_BYTES = 512 * 1024 * 1024
MAX_FILES = 4096
MIB = 1024 * 1024
GPU_UUID = re.compile(r"GPU-[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}")
GPU_RUNTIME_PROBES = {
    "amd": ("rocminfo", r"^[ \t]*Device Type:[ \t]+(?:CL_DEVICE_TYPE_)?GPU[ \t]*$"),
    "intel": ("sycl-ls", r"^[ \t]*\[(?:ext_oneapi_)?level_zero:gpu:[0-9]+\][ \t]+Intel\b"),
}


def read_exact(size):
    data = INPUT.read(size)
    if len(data) != size:
        raise EOFError("incomplete job input")
    return data


def frame(tag, payload):
    OUTPUT.write(tag + struct.pack(">I", len(payload)) + payload)
    OUTPUT.flush()


def json_bytes(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":")).encode()


def relative(value):
    if not isinstance(value, str) or len(value.encode()) > 1024:
        raise ValueError("invalid workspace path")
    for part in value.split("/"):
        if (not part or part.casefold() in (".", "..", ".git")
                or any(char in '\\:*?"<>|' or ord(char) < 32 for char in part)):
            raise ValueError("invalid workspace path")
    return value


def checksum(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def parse_request():
    size, = struct.unpack(">I", read_exact(4))
    if size > 1024 * 1024:
        raise ValueError("job manifest exceeds the limit")
    job = json.loads(read_exact(size))
    if job["version"] != 2 or not 1 <= job["timeout_secs"] <= 3600:
        raise ValueError("unsupported job version or runtime limit")
    repeat = job.get("repeat", 1)
    if type(repeat) is not int or not 1 <= repeat < 2**32:
        raise ValueError("invalid repeat count")
    job["repeat"] = repeat
    command = job["command"]
    if command is not None and (not isinstance(command, list) or not command
                                or not all(isinstance(arg, str) for arg in command)):
        raise ValueError("expected a program and its arguments")
    if len(job["inputs"]) > MAX_FILES or len(job["outputs"]) > MAX_FILES:
        raise ValueError("too many job files")
    total = 0
    names = set()
    for item in job["inputs"]:
        name = relative(item["path"]).casefold()
        if name in names or type(item["size"]) is not int or item["size"] < 0:
            raise ValueError("duplicate input or invalid size")
        names.add(name)
        total += item["size"]
        if total > MAX_BYTES or not re.fullmatch("[0-9a-f]{64}", item["sha256"]):
            raise ValueError("invalid input checksum or total size")
    for path in job["outputs"]:
        relative(path)
    return job


def cgroups():
    """Yield the process's cgroup v2 and the ancestors visible at the usual mount."""
    mount = Path("/sys/fs/cgroup")
    group = next((line[3:] for line in Path("/proc/self/cgroup").read_text().splitlines()
                  if line.startswith("0::/")), None)
    if group is None:
        return
    # Cgroup namespaces can render an inaccessible ancestor with '..'.
    relative_group = Path(group.lstrip("/"))
    if ".." in relative_group.parts:
        return
    leaf = mount / relative_group
    if leaf.is_dir():
        yield leaf
        for parent in leaf.parents:
            if parent == mount or mount in parent.parents:
                yield parent


def cgroup_value(path, name):
    try:
        return (path / name).read_text().strip()
    except OSError:
        return None


def cpu_and_ram():
    if sys.platform != "linux":
        raise ValueError("resource inspection requires Linux or WSL")
    affinity = len(os.sched_getaffinity(0))
    cpu_capacity = affinity
    ram_bytes = next(int(line.split()[1]) * 1024
                     for line in Path("/proc/meminfo").read_text().splitlines()
                     if line.startswith("MemAvailable:"))
    constrained = False
    for group in cgroups():
        cpu_max = cgroup_value(group, "cpu.max")
        if cpu_max:
            quota, period = cpu_max.split()
            if quota != "max":
                cpu_capacity = min(cpu_capacity, int(quota) / int(period))
                constrained = True
        memory_max = cgroup_value(group, "memory.max")
        current = cgroup_value(group, "memory.current")
        if memory_max and memory_max != "max" and current is not None:
            ram_bytes = min(ram_bytes, max(0, int(memory_max) - int(current)))
            constrained = True
    return {
        "logical_cpus_in_affinity": affinity,
        "cpu_capacity": cpu_capacity,
        "available_ram_mib": ram_bytes // MIB,
        "visible_cgroup_v2_limit": constrained,
    }


def mib(value):
    return int(value) if value.isascii() and value.isdecimal() else None


def nvidia_gpus():
    smi = shutil.which("nvidia-smi")
    if smi is None and Path("/usr/lib/wsl/lib/nvidia-smi").is_file():
        smi = "/usr/lib/wsl/lib/nvidia-smi"
    if smi is None:
        return "nvidia-smi unavailable", []
    mask = os.environ.get("CUDA_VISIBLE_DEVICES")
    allowed = None if mask is None else {part.strip() for part in mask.split(",") if part.strip()}
    if allowed is not None and not allowed:
        return "CUDA visibility is disabled", []
    if allowed is not None and any(not GPU_UUID.fullmatch(part) for part in allowed):
        return "existing CUDA visibility mask requires full GPU UUIDs", []
    allowed = None if allowed is None else {part.lower() for part in allowed}
    try:
        result = subprocess.run(
            [smi, "--query-gpu=uuid,name,memory.total,memory.free", "--format=csv,noheader,nounits"],
            capture_output=True, text=True, encoding="utf-8", timeout=8, check=True,
        )
        gpus = []
        for row in csv.reader(result.stdout.splitlines(), skipinitialspace=True):
            uuid, name, total, free = [item.strip() for item in row]
            if not GPU_UUID.fullmatch(uuid):
                return "invalid NVIDIA inventory response", []
            if allowed is None or uuid.lower() in allowed:
                gpus.append({"uuid": uuid, "name": name, "total_vram_mib": mib(total),
                             "free_vram_mib": mib(free)})
    except (OSError, ValueError, subprocess.SubprocessError):
        return "NVIDIA inventory query failed", []
    if not gpus:
        return "no visible NVIDIA GPUs", []
    return "detected by nvidia-smi", gpus


def gpu_runtime(vendor):
    tool, pattern = GPU_RUNTIME_PROBES[vendor]
    executable = shutil.which(tool)
    if executable is None:
        return {"available": False, "status": f"{tool} unavailable"}
    try:
        result = subprocess.run(
            [executable], capture_output=True, text=True, encoding="utf-8",
            errors="replace", timeout=5, check=True,
        )
    except (OSError, subprocess.SubprocessError):
        return {"available": False, "status": f"{tool} probe failed"}
    available = bool(re.search(pattern, result.stdout, re.MULTILINE))
    status = f"detected by {tool}" if available else f"no visible GPU reported by {tool}"
    return {"available": available, "status": status}


def inspect():
    status, gpus = nvidia_gpus()
    return {
        "os": sys.platform,
        "arch": platform.machine(),
        "python": platform.python_version(),
        **cpu_and_ram(),
        "nvidia_status": status,
        "nvidia_gpus": gpus,
        "gpu_runtimes": {vendor: gpu_runtime(vendor) for vendor in GPU_RUNTIME_PROBES},
    }


def admit(requirements):
    cpus = requirements["min_cpus"]
    ram = requirements["min_ram_mib"]
    if cpus is not None or ram is not None:
        resources = cpu_and_ram()
        if cpus is not None and resources["cpu_capacity"] < cpus:
            raise ValueError(f"requires {cpus} logical CPUs, capacity is {resources['cpu_capacity']}")
        if ram is not None and resources["available_ram_mib"] < ram:
            raise ValueError(f"requires {ram} MiB RAM, available estimate is {resources['available_ram_mib']} MiB")
    gpu = requirements["gpu"]
    if gpu is None:
        return None
    if gpu in ("amd", "intel"):
        if requirements["min_vram_mib"] is not None:
            raise ValueError("--min-vram-mib requires NVIDIA GPU selection")
        runtime = gpu_runtime(gpu)
        if not runtime["available"]:
            backend = "AMD ROCm" if gpu == "amd" else "Intel Level Zero"
            raise ValueError(f"{backend} GPU required: {runtime['status']}")
        return None
    if gpu != "auto" and not GPU_UUID.fullmatch(gpu):
        raise ValueError("use 'auto', a full NVIDIA GPU UUID, 'amd', or 'intel'")
    status, devices = nvidia_gpus()
    if not devices:
        raise ValueError(f"NVIDIA GPU required: {status}")
    vram = requirements["min_vram_mib"]
    eligible = [
        device for device in devices
        if (gpu == "auto" or gpu.lower() == device["uuid"].lower())
        and (vram is None or (device["free_vram_mib"] is not None
                              and device["free_vram_mib"] >= vram))
    ]
    if not eligible:
        raise ValueError("no visible NVIDIA GPU matches the requested UUID and free VRAM")
    return max(eligible, key=lambda device: device["free_vram_mib"] or 0)["uuid"]


def cache_root(enabled):
    if not enabled:
        return None
    root = Path(os.environ.get("XDG_CACHE_HOME") or Path.home() / ".cache")
    cache = root / "memlink" / "inputs-v1"
    cache.mkdir(parents=True, mode=0o700, exist_ok=True)
    if cache.is_symlink() or cache.stat().st_mode & 0o077:
        raise ValueError("MemLink cache directory must be private")
    return cache


def reuse(cache, target, item):
    if cache is None:
        return False
    blob = cache / item["sha256"]
    if not blob.is_file() or blob.is_symlink() or blob.stat().st_size != item["size"]:
        return False
    shutil.copyfile(blob, target)
    if checksum(target) == item["sha256"]:
        return True
    target.unlink()
    return False


def remember(cache, source, item):
    if cache is None:
        return
    blob = cache / item["sha256"]
    with (cache / "lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        used = count = 0
        for path in cache.iterdir():
            if path != blob and re.fullmatch("[0-9a-f]{64}", path.name) and path.is_file():
                count += 1
                used += path.stat().st_size
        if count >= MAX_FILES or used + item["size"] > MAX_BYTES:
            return
        fd, name = tempfile.mkstemp(dir=cache)
        pending = Path(name)
        try:
            with os.fdopen(fd, "wb") as destination, source.open("rb") as data:
                shutil.copyfileobj(data, destination)
            os.replace(pending, blob)
        finally:
            pending.unlink(missing_ok=True)


def stage(work, job):
    cache = cache_root(job["cache"])
    needed = []
    for index, item in enumerate(job["inputs"]):
        target = work / item["path"]
        target.parent.mkdir(parents=True, exist_ok=True)
        if not reuse(cache, target, item):
            needed.append(index)
    frame(b"N", json_bytes(needed))
    for index in needed:
        item = job["inputs"][index]
        target = work / item["path"]
        digest = hashlib.sha256()
        remaining = item["size"]
        with target.open("xb") as destination:
            while remaining:
                data = read_exact(min(CHUNK, remaining))
                destination.write(data)
                digest.update(data)
                remaining -= len(data)
        if digest.hexdigest() != item["sha256"]:
            raise ValueError(f"upload checksum mismatch for {item['path']!r}")
        remember(cache, target, item)
    for item in job["inputs"]:
        if item["executable"]:
            (work / item["path"]).chmod(0o700)


def execute(work, args, deadline, gpu):
    if deadline <= time.monotonic():
        raise TimeoutError
    env = None if gpu is None else {**os.environ, "CUDA_VISIBLE_DEVICES": gpu}
    try:
        child = subprocess.Popen(args, cwd=work, stdin=subprocess.DEVNULL,
                                 stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                 start_new_session=True, env=env)
    except FileNotFoundError:
        frame(b"E", b"memlink worker: program not found on the worker\n")
        return 127
    except PermissionError:
        frame(b"E", b"memlink worker: program cannot be executed\n")
        return 126

    with child, selectors.DefaultSelector() as streams:
        streams.register(child.stdout, selectors.EVENT_READ, b"O")
        streams.register(child.stderr, selectors.EVENT_READ, b"E")
        try:
            while streams.get_map():
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise TimeoutError
                for key, _ in streams.select(remaining):
                    data = os.read(key.fd, CHUNK)
                    if data:
                        frame(key.data, data)
                    else:
                        streams.unregister(key.fileobj)
            result = child.wait(timeout=max(0, deadline - time.monotonic()))
            return result if result >= 0 else 128 - result
        finally:
            if streams.get_map() or child.poll() is None:
                try:
                    os.killpg(child.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass


def artifacts(work, paths):
    total = 0
    for name in paths:
        source = work / name
        if source.is_symlink() or not source.resolve(strict=True).is_relative_to(work) or not source.is_file():
            raise ValueError(f"artifact is not a regular workspace file: {name!r}")
        metadata = source.stat()
        size = metadata.st_size
        total += size
        if total > MAX_BYTES:
            raise ValueError("artifacts exceed the per-job limit")
        frame(b"A", json_bytes({
            "path": name,
            "size": size,
            "sha256": checksum(source),
            "executable": bool(metadata.st_mode & 0o100),
        }))
        with source.open("rb") as file:
            remaining = size
            while remaining:
                chunk = file.read(min(CHUNK, remaining))
                if not chunk:
                    raise EOFError("artifact changed during download")
                OUTPUT.write(chunk)
                remaining -= len(chunk)
        OUTPUT.flush()


def main():
    os.umask(0o077)
    job = parse_request()
    if job["command"] is None:
        frame(b"P", json_bytes(inspect()))
        return
    try:
        gpu = admit(job["requirements"])
    except ValueError as error:
        frame(b"R", json_bytes(str(error)))
        return
    frame(b"S", json_bytes(gpu))
    # Even a job with no input files must wait for the client to select this worker.
    if INPUT.read(1) != b"S":
        return
    with tempfile.TemporaryDirectory(prefix="memlink-job-") as workspace:
        work = Path(workspace).resolve()
        stage(work, job)
        deadline = time.monotonic() + job["timeout_secs"]
        for _ in range(job["repeat"]):
            try:
                result = execute(work, job["command"], deadline, gpu)
            except (TimeoutError, subprocess.TimeoutExpired):
                frame(b"E", b"memlink worker: command timed out\n")
                result = 124
            if result != 0:
                break
        if result == 0:
            artifacts(work, job["outputs"])
    frame(b"D", bytes((result,)))


try:
    main()
except (ValueError, TypeError, KeyError, OSError, EOFError) as error:
    print(f"memlink worker: {error}", file=sys.stderr)
    sys.exit(1)
