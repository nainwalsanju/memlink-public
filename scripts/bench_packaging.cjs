const fs = require("node:fs");
const path = require("node:path");
const crypto = require("node:crypto");
const zlib = require("node:zlib");
const { spawnSync } = require("node:child_process");
const { performance } = require("node:perf_hooks");

const [peer, windowsPath, linuxPath] = process.argv.slice(2);
if (!peer || !windowsPath || !linuxPath) {
  throw new Error("Usage: node scripts/bench_packaging.cjs <ssh-target> <memlink.exe> <linux-binary>");
}
const client = path.resolve(windowsPath);
const linuxBinary = path.resolve(linuxPath);
const id = crypto.randomBytes(5).toString("hex");
const proofDir = path.resolve(__dirname, "../target/network-packaging-proof");
fs.mkdirSync(proofDir, { recursive: true });
const folder = fs.mkdtempSync(path.join(proofDir, "run-"));
const image = "memlink-native-ssh-proof:1.100.1";
const container = "memlink-package-" + id;
const archive = "bundle.tar.gz";
const sshOpts = ["-T", "-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=yes",
  "-o", "ConnectTimeout=5", "-o", "ConnectionAttempts=1", "-o", "ServerAliveInterval=5",
  "-o", "ServerAliveCountMax=2", "--", peer];
const compression = 'export LC_ALL=C; unset GZIP; time -p gzip -n -6 -c -- "input.tar" > "bundle.tar.gz"';
const data = { worker_version: null, local_version: null, setup: null, artifacts: [], samples: [] };
const hash = bytes => crypto.createHash("sha256").update(bytes).digest("hex");
const msSince = start => Math.round(performance.now() - start);
const stdout = result => result.stdout.toString("utf8").trim();
let remoteDir;
let running = false;

function call(label, exe, args, input) {
  const result = spawnSync(exe, args, {
    input, cwd: folder, windowsHide: true, timeout: 25000,
    killSignal: "SIGKILL", maxBuffer: 16 * 1024 * 1024,
  });
  if (result.status !== 0) {
    const message = (result.stderr ?? Buffer.alloc(0)).toString().trim();
    throw new Error(label + " failed (" + (result.error?.message ?? (result.status ?? result.signal)) + "): " + message);
  }
  return result;
}

function ssh(label, command, input) {
  return call(label, "ssh.exe", [...sshOpts, "wsl -d Ubuntu -e " + command], input);
}

function bash(label, body) {
  return ssh(label, "bash -s", "set -euo pipefail\n" + body + "\n");
}

function workerMilliseconds(result) {
  return [...result.stderr.toString().matchAll(/^real\s+(\d+(?:\.\d+)?)/gm)]
    .map(match => Math.round(Number(match[1]) * 1000));
}

function writeEvidence() {
  const columns = ["route", "sample", "commands", "wall_ms", "worker_ms", "input_file_bytes",
    "returned_archive_bytes", "receipt_bytes", "archive_bytes", "sha256"];
  fs.writeFileSync(path.join(folder, "summary.json"), JSON.stringify(data, null, 2) + "\n");
  fs.writeFileSync(path.join(folder, "samples.csv"),
    columns.join(",") + "\n" + data.samples.map(row => columns.map(key => row[key]).join(",")).join("\n") + "\n");
}

function checkArchive(bytes, inputHash) {
  const unpacked = zlib.gunzipSync(bytes);
  if (hash(unpacked) !== inputHash) throw new Error("Archive decompressed to different input bytes");
  return hash(bytes);
}

function record(route, sample, wallMs, result, values, commands = 1) {
  const workerTimes = workerMilliseconds(result);
  if (workerTimes.length !== commands) throw new Error("Unexpected number of gzip runs for " + route);
  const row = { route, sample, commands, wall_ms: wallMs, worker_ms: workerTimes.reduce((a, b) => a + b, 0), ...values };
  data.samples.push(row);
  writeEvidence();
  console.log(JSON.stringify(row));
}

try {
  const packageDir = path.join(folder, "release");
  fs.mkdirSync(packageDir);
  fs.copyFileSync(client, path.join(packageDir, "memlink.exe"));
  fs.copyFileSync(linuxBinary, path.join(packageDir, "memlink-linux"));
  fs.writeFileSync(path.join(packageDir, "benchmark-id.txt"), id + "\n");
  call("Build input tar", "tar.exe", ["-cf", "input.tar", "-C", "release", "memlink.exe", "memlink-linux", "benchmark-id.txt"]);
  const input = fs.readFileSync(path.join(folder, "input.tar"));
  const inputHash = hash(input);
  data.input_bytes = input.length;
  data.input_sha256 = inputHash;
  data.artifacts = ["memlink.exe", "memlink-linux"].map(name => {
    const bytes = fs.readFileSync(path.join(packageDir, name));
    return { name, bytes: bytes.length, sha256: hash(bytes) };
  });

  const prep = stdout(bash("Create remote test workspace", 'mktemp -d /tmp/memlink-package-XXXXXXXX\n gzip --version | sed -n "1p"')).split(/\r?\n/);
  if (!/^\/tmp\/memlink-package-[A-Za-z0-9]{8}$/.test(prep[0])) throw new Error("Unexpected temporary path");
  remoteDir = prep[0];
  data.worker_version = prep[1];
  const setupStart = performance.now();
  ssh("Stage input for plain SSH", "dd of=" + remoteDir + "/input.tar status=none", input);
  data.setup = { plain_ssh_input_bytes: input.length, stage_wall_ms: msSince(setupStart) };
  if (!stdout(ssh("Verify remote input", "sha256sum " + remoteDir + "/input.tar")).startsWith(inputHash + " ")) {
    throw new Error("Plain SSH input fingerprint mismatch");
  }
  call("Start isolated local worker", "docker.exe", ["run", "--detach", "--rm", "--network", "none",
    "--cpus", "2", "--memory", "512m", "--cap-drop", "ALL", "--security-opt", "no-new-privileges",
    "--name", container, "--mount", "type=bind,source=" + folder + ",target=/bench", image, "sleep", "240"]);
  running = true;
  data.local_version = stdout(call("Local gzip version", "docker.exe", ["exec", container, "gzip", "--version"])).split(/\r?\n/)[0];

  function memlink(route, sample, commands = 1) {
    const output = "result-" + route + "-" + sample;
    const start = performance.now();
    const result = call("MemLink " + route, client, ["run", "--on", peer, "--wsl", "Ubuntu", "--cache",
      "--timeout-secs", "15", "--repeat", String(commands),
      "--input", "input.tar", "--output", archive, "--out-dir", output,
      "--", "bash", "-c", compression]);
    const wall = msSince(start);
    const upload = /uploaded (\d+) bytes in (\d+) files, (\d+) reused/.exec(result.stderr.toString());
    if (!upload) throw new Error("MemLink transfer counters missing");
    const sent = Number(upload[1]);
    if (route === "memlink-cold" ? sent !== input.length : sent !== 0 || Number(upload[3]) !== 1) {
      throw new Error("Unexpected cache state for " + route + ": " + upload[0]);
    }
    const bytes = fs.readFileSync(path.join(folder, output, archive));
    record(route, sample, wall, result, { input_file_bytes: sent, returned_archive_bytes: bytes.length,
      receipt_bytes: 0, archive_bytes: bytes.length, sha256: checkArchive(bytes, inputHash) }, commands);
  }

  function local(sample) {
    const start = performance.now();
    const result = call("Local archive", "docker.exe", ["exec", "--workdir", "/bench", container, "bash", "-c", compression]);
    const wall = msSince(start);
    const bytes = fs.readFileSync(path.join(folder, archive));
    record("local-docker", sample, wall, result, { input_file_bytes: 0, returned_archive_bytes: 0,
      receipt_bytes: 0, archive_bytes: bytes.length, sha256: checkArchive(bytes, inputHash) });
  }

  function plain(sample, commands = 1) {
    const route = commands === 1 ? "ssh-resident" : "ssh-batch-3-return";
    const start = performance.now();
    const result = bash("Plain SSH with artifact", 'cd -- "' + remoteDir + '"\nfor ((i=0; i<' + commands + '; i++)); do\n'
      + compression + '\ndone\ncat -- "bundle.tar.gz"');
    fs.writeFileSync(path.join(folder, "result-" + route + "-" + sample + ".tar.gz"), result.stdout);
    const wall = msSince(start);
    record(route, sample, wall, result, { input_file_bytes: 0, returned_archive_bytes: result.stdout.length,
      receipt_bytes: 0, archive_bytes: result.stdout.length, sha256: checkArchive(result.stdout, inputHash) }, commands);
  }

  function retained(route, sample, jobs) {
    const start = performance.now();
    const result = bash("Plain SSH with receipt", 'cd -- "' + remoteDir + '"\nfor round in $(seq 1 ' + jobs + '); do\n'
      + compression + '\nprintf "%s " "$(wc -c < bundle.tar.gz)"\nsha256sum -- bundle.tar.gz\ndone');
    const wall = msSince(start);
    const receipts = stdout(result).split(/\r?\n/).map(line => /^(\d+) ([a-f0-9]{64})  bundle\.tar\.gz$/.exec(line));
    if (receipts.length !== jobs || receipts.some(entry => !entry)) throw new Error("Bad receipt from worker");
    const remoteHash = data.samples.find(row => row.route === "ssh-resident")?.sha256;
    if (!remoteHash || receipts.some(entry => entry[2] !== remoteHash)) throw new Error("Retained archive differs from verified remote archive");
    record(route, sample, wall, result, { input_file_bytes: 0, returned_archive_bytes: 0,
      receipt_bytes: result.stdout.length, archive_bytes: Number(receipts[0][1]), sha256: remoteHash }, jobs);
  }

  memlink("memlink-cold", 1);
  for (let sample = 1; sample <= 3; sample++) {
    local(sample);
    if (sample % 2 === 1) {
      plain(sample);
      memlink("memlink-warm", sample);
      plain(sample, 3);
      memlink("memlink-batch-3", sample, 3);
    } else {
      memlink("memlink-warm", sample);
      plain(sample);
      memlink("memlink-batch-3", sample, 3);
      plain(sample, 3);
    }
    retained("ssh-keep-output", sample, 1);
  }
  retained("ssh-batch-3-keep-output", 1, 3);
  console.log("Verified all archives and receipts. Evidence: " + folder);
} finally {
  let cleanupFailed = false;
  if (remoteDir) {
    try {
      bash("Remove this run's temporary files", 'cd -- "' + remoteDir + '"\ntest -O .\nrm -f -- "input.tar" "bundle.tar.gz"\ncd -- /tmp\nrmdir -- "' + remoteDir + '"');
      data.remote_scratch_removed = true;
    } catch (error) {
      cleanupFailed = true;
      data.remote_scratch_removed = false;
      console.error(error.message);
    }
  }
  if (running) {
    try {
      call("Stop local worker", "docker.exe", ["stop", "--time", "2", container]);
      data.local_container_stopped = true;
    } catch (error) {
      cleanupFailed = true;
      data.local_container_stopped = false;
      console.error(error.message);
    }
  }
  writeEvidence();
  if (cleanupFailed) process.exitCode = 1;
}
