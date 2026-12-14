mod files;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::time::timeout;

use crate::{
    cli::{Requirements, RunArgs, WorkerTarget},
    ssh,
};

const MAX_BYTES: u64 = 512 * 1024 * 1024;
const MAX_FILES: usize = 4096;
const MAX_MANIFEST: usize = 1024 * 1024;
const MAX_FRAME: usize = 128 * 1024;
const WORKER_START_TIMEOUT: Duration = Duration::from_secs(25);
const WORKER: &str = include_str!("worker.py");
// The worker source and manifest travel through stdin. Only this fixed command
// and a validated optional WSL name enter the remote login shell.
const BOOTSTRAP: &str =
    "import sys;exec(sys.stdin.buffer.read(int(sys.stdin.buffer.readline(16))))";

#[derive(Serialize)]
struct Request<'a> {
    version: u8,
    command: Option<&'a [String]>,
    requirements: &'a Requirements,
    timeout_secs: u32,
    repeat: u32,
    cache: bool,
    inputs: &'a [files::Input],
    outputs: &'a [String],
}

#[derive(Deserialize)]
struct Artifact {
    path: String,
    size: u64,
    sha256: String,
    executable: bool,
}

struct Connection {
    child: Child,
    input: ChildStdin,
    output: ChildStdout,
}

fn launcher(target: Option<&str>, wsl: Option<&str>) -> io::Result<Command> {
    if let Some(target) = target {
        let launch = format!("python3 -I -c \"{BOOTSTRAP}\"");
        return ssh::command(target, wsl, &launch);
    }
    let mut command = match wsl {
        Some(distro) if cfg!(windows) && ssh::safe_name(distro) => {
            let mut command = Command::new("wsl.exe");
            command.args(["-d", distro, "-e", "python3"]);
            command
        }
        Some(_) => {
            return Err(invalid(
                "--local --wsl requires Windows and a valid distro name",
            ))
        }
        None if cfg!(target_os = "linux") => Command::new("python3"),
        None => {
            return Err(invalid(
                "--local requires Linux or --wsl <DISTRO> on Windows",
            ))
        }
    };
    command.args(["-I", "-c", BOOTSTRAP]);
    Ok(command)
}

fn destinations(options: &WorkerTarget) -> impl Iterator<Item = Option<&str>> {
    options
        .on
        .iter()
        .map(|target| Some(target.as_str()))
        .chain(options.local.then_some(None))
}

pub(crate) async fn inspect(options: WorkerTarget) -> io::Result<()> {
    let request = Request {
        version: 2,
        command: None,
        requirements: &Requirements::default(),
        timeout_secs: 1,
        repeat: 1,
        cache: false,
        inputs: &[],
        outputs: &[],
    };
    for target in destinations(&options) {
        let (connection, tag, data) =
            connect(launcher(target, options.wsl.as_deref())?, &request).await?;
        let Connection {
            mut child,
            input,
            output: _,
        } = connection;
        drop(input);
        if tag != b'P'
            || !timeout(WORKER_START_TIMEOUT, child.wait())
                .await
                .map_err(|_| {
                    io::Error::new(io::ErrorKind::TimedOut, "worker inspection did not exit")
                })??
                .success()
        {
            return Err(invalid("worker did not complete inspection"));
        }
        let profile: serde_json::Value = serde_json::from_slice(&data)?;
        if !profile.is_object() {
            return Err(invalid("invalid worker profile"));
        }
        println!(
            "{}",
            serde_json::json!({"worker": target.unwrap_or("local"), "profile": profile})
        );
    }
    Ok(())
}

pub(crate) async fn run(job: RunArgs, quiet: bool) -> io::Result<ExitCode> {
    let workers = destinations(&job.target)
        .map(|target| {
            Ok((
                target.unwrap_or("local"),
                launcher(target, job.target.wsl.as_deref())?,
            ))
        })
        .collect::<io::Result<Vec<_>>>()?;
    let inputs = files::collect(job.workspace.as_deref(), &job.input)?;
    let outputs = job
        .output
        .iter()
        .map(|path| files::relative(path))
        .collect::<io::Result<Vec<_>>>()?;
    if outputs.len() > MAX_FILES {
        return Err(invalid("too many output files"));
    }
    files::validate_paths(outputs.iter().map(String::as_str))?;
    let request = Request {
        version: 2,
        command: Some(&job.command),
        requirements: &job.requirements,
        timeout_secs: job.timeout_secs,
        repeat: job.repeat,
        cache: job.cache,
        inputs: &inputs,
        outputs: &outputs,
    };
    let staged = job.out_dir.as_deref().map(StagedOutput::new).transpose()?;
    let mut failures = Vec::new();
    let deadline = Duration::from_secs(u64::from(job.timeout_secs) + 120);
    for (label, command) in workers {
        match connect(command, &request).await {
            Ok((connection, b'S', data)) => {
                let gpu: Option<String> = serde_json::from_slice(&data)?;
                if !quiet {
                    match (gpu, job.requirements.gpu.as_deref()) {
                        (Some(uuid), _) => {
                            eprintln!("memlink: selected {label} with NVIDIA GPU {uuid}")
                        }
                        (None, Some("amd")) => eprintln!("memlink: selected {label} with AMD ROCm"),
                        (None, Some("intel")) => {
                            eprintln!("memlink: selected {label} with Intel Level Zero")
                        }
                        (None, _) => eprintln!("memlink: selected {label}"),
                    }
                }
                // After approval this worker may execute the job. Never retry it elsewhere.
                let code = timeout(deadline, execute(connection, &request, staged, quiet))
                    .await
                    .map_err(|_| {
                        io::Error::new(
                            io::ErrorKind::TimedOut,
                            "native run connection deadline expired",
                        )
                    })??;
                return Ok(ExitCode::from(code));
            }
            Ok((_, b'R', data)) => {
                let reason: String = serde_json::from_slice(&data)?;
                failures.push(format!("{label}: {reason}"));
            }
            Ok(_) => failures.push(format!("{label}: unexpected worker readiness response")),
            Err(error) => failures.push(format!("{label}: {error}")),
        }
        if !quiet {
            eprintln!(
                "memlink: skipped {}",
                failures.last().expect("worker failure recorded")
            );
        }
    }
    Err(io::Error::other(format!(
        "no worker accepted the job\n{}",
        failures.join("\n")
    )))
}

async fn connect(command: Command, job: &Request<'_>) -> io::Result<(Connection, u8, Vec<u8>)> {
    timeout(WORKER_START_TIMEOUT, start_worker(command, job))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "worker readiness deadline expired"))?
}

async fn start_worker(
    mut worker: Command,
    job: &Request<'_>,
) -> io::Result<(Connection, u8, Vec<u8>)> {
    let manifest = serde_json::to_vec(job)?;
    if manifest.len() > MAX_MANIFEST {
        return Err(invalid("job description is too large"));
    }
    let mut child = worker
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut input = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("worker stdin unavailable"))?;
    let mut output = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("worker stdout unavailable"))?;
    input
        .write_all(format!("{}\n", WORKER.len()).as_bytes())
        .await?;
    input.write_all(WORKER.as_bytes()).await?;
    input.write_u32(manifest.len() as u32).await?;
    input.write_all(&manifest).await?;
    input.flush().await?;

    let (tag, data) = worker_ready(&mut output).await?;
    Ok((
        Connection {
            child,
            input,
            output,
        },
        tag,
        data,
    ))
}

async fn execute(
    connection: Connection,
    job: &Request<'_>,
    staged: Option<StagedOutput>,
    quiet: bool,
) -> io::Result<u8> {
    let Connection {
        mut child,
        mut input,
        mut output,
    } = connection;
    input.write_u8(b'S').await?;
    let (tag, data) = frame(&mut output).await?;
    if tag != b'N' {
        return Err(invalid("worker did not request files after approval"));
    }
    let needed: Vec<usize> = serde_json::from_slice(&data)?;
    if needed.iter().any(|&index| index >= job.inputs.len())
        || needed.windows(2).any(|pair| pair[0] >= pair[1])
    {
        return Err(invalid("worker requested invalid input indexes"));
    }
    let mut uploaded = 0u64;
    for &index in &needed {
        let file = &job.inputs[index];
        let mut source = tokio::fs::File::open(&file.source).await?;
        if source.metadata().await?.len() != file.size
            || tokio::io::copy(&mut (&mut source).take(file.size), &mut input).await? != file.size
        {
            return Err(invalid(format!(
                "input changed during upload: {}",
                file.path
            )));
        }
        uploaded += file.size;
    }
    input.shutdown().await?;
    drop(input);
    if !quiet {
        eprintln!(
            "memlink: uploaded {uploaded} bytes in {} files, {} reused",
            needed.len(),
            job.inputs.len() - needed.len()
        );
    }

    let mut received = 0;
    let mut total = 0u64;
    let code = loop {
        let (tag, data) = frame(&mut output).await?;
        match tag {
            b'O' => write_log(tokio::io::stdout(), &data).await?,
            b'E' => write_log(tokio::io::stderr(), &data).await?,
            b'A' => {
                let artifact: Artifact = serde_json::from_slice(&data)?;
                let expected = job
                    .outputs
                    .get(received)
                    .ok_or_else(|| invalid("unexpected artifact"))?;
                if &artifact.path != expected {
                    return Err(invalid("worker returned an unexpected artifact path"));
                }
                total = total
                    .checked_add(artifact.size)
                    .filter(|size| *size <= MAX_BYTES)
                    .ok_or_else(|| invalid("artifacts exceed the per-job limit"))?;
                let stage = staged
                    .as_ref()
                    .ok_or_else(|| invalid("artifact destination missing"))?;
                receive_file(
                    &mut output,
                    &stage.temporary.path().join(expected),
                    &artifact,
                )
                .await?;
                received += 1;
            }
            b'D' if data.len() == 1 => break data[0],
            _ => return Err(invalid("unrecognized worker response")),
        }
    };
    if !child.wait().await?.success() {
        return Err(io::Error::other(
            "SSH worker transport failed after sending a job status",
        ));
    }
    if code == 0 {
        if received != job.outputs.len() {
            return Err(invalid("worker omitted a requested artifact"));
        }
        if let Some(stage) = staged {
            stage.publish()?;
        }
    }
    Ok(code)
}

async fn frame(reader: &mut (impl AsyncReadExt + Unpin)) -> io::Result<(u8, Vec<u8>)> {
    let tag = reader.read_u8().await?;
    Ok((tag, frame_body(reader).await?))
}

async fn frame_body(reader: &mut (impl AsyncReadExt + Unpin)) -> io::Result<Vec<u8>> {
    let size = reader.read_u32().await? as usize;
    if size > MAX_FRAME {
        return Err(invalid("worker response frame exceeds the limit"));
    }
    let mut data = vec![0; size];
    reader.read_exact(&mut data).await?;
    Ok(data)
}

async fn worker_ready(reader: &mut (impl AsyncReadExt + Unpin)) -> io::Result<(u8, Vec<u8>)> {
    let first = reader.read_u8().await.map_err(|error| {
        io::Error::new(
            error.kind(),
            "worker closed before acknowledging the request",
        )
    })?;
    if matches!(first, b'P' | b'R' | b'S') {
        return Ok((first, frame_body(reader).await?));
    }
    // Windows WSL can write UTF-16LE startup errors to stdout before Python runs.
    let mut bytes = vec![first];
    let _ = timeout(
        Duration::from_secs(2),
        reader.take(2047).read_to_end(&mut bytes),
    )
    .await;
    let message = if bytes.get(1) == Some(&0) || bytes.starts_with(&[0xff, 0xfe]) {
        String::from_utf16_lossy(
            &bytes
                .as_chunks::<2>()
                .0
                .iter()
                .copied()
                .map(u16::from_le_bytes)
                .collect::<Vec<_>>(),
        )
    } else {
        String::from_utf8_lossy(&bytes).into_owned()
    };
    let message: String = message
        .chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .take(512)
        .collect();
    Err(io::Error::other(format!(
        "worker startup failed\n{}",
        message.trim()
    )))
}

async fn write_log(mut writer: impl AsyncWriteExt + Unpin, data: &[u8]) -> io::Result<()> {
    writer.write_all(data).await?;
    writer.flush().await
}

async fn receive_file(
    reader: &mut (impl AsyncReadExt + Unpin),
    path: &Path,
    artifact: &Artifact,
) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .await?;
    let mut hash = Sha256::new();
    let mut remaining = artifact.size;
    let mut buffer = vec![0; 64 * 1024];
    while remaining > 0 {
        let size = remaining.min(buffer.len() as u64) as usize;
        reader.read_exact(&mut buffer[..size]).await?;
        hash.update(&buffer[..size]);
        file.write_all(&buffer[..size]).await?;
        remaining -= size as u64;
    }
    file.flush().await?;
    if format!("{:x}", hash.finalize()) != artifact.sha256 {
        return Err(invalid("artifact checksum mismatch"));
    }
    if artifact.executable {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            tokio::fs::set_permissions(path, fs::Permissions::from_mode(0o700)).await?;
        }
    }
    Ok(())
}

struct StagedOutput {
    destination: PathBuf,
    temporary: TempDir,
}

impl StagedOutput {
    fn new(destination: &Path) -> io::Result<Self> {
        let name = destination
            .file_name()
            .ok_or_else(|| invalid("invalid artifact directory"))?;
        let parent = destination
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let parent = fs::canonicalize(parent)?;
        let destination = parent.join(name);
        if destination.symlink_metadata().is_ok() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "artifact directory already exists",
            ));
        }
        Ok(Self {
            destination,
            temporary: tempfile::tempdir_in(parent)?,
        })
    }

    fn publish(self) -> io::Result<()> {
        // Reserve the destination exclusively. Concurrent jobs never replace an
        // existing directory, and the files are verified before any are moved.
        fs::create_dir(&self.destination)?;
        for entry in fs::read_dir(self.temporary.path())? {
            let entry = entry?;
            fs::rename(entry.path(), self.destination.join(entry.file_name()))?;
        }
        Ok(())
    }
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn worker(root: &Path) -> Command {
        let mut command = Command::new("python3");
        command
            .args(["-I", "-c", BOOTSTRAP])
            .env("XDG_CACHE_HOME", root.join("cache"));
        command
    }

    fn git(root: &Path, args: &[&str]) {
        assert!(std::process::Command::new("git")
            .args(args)
            .current_dir(root)
            .status()
            .unwrap()
            .success());
    }

    async fn execute_test(
        command: Command,
        job: &Request<'_>,
        destination: Option<&Path>,
    ) -> io::Result<u8> {
        let (connection, tag, _) = connect(command, job).await?;
        assert_eq!(tag, b'S');
        let staged = destination.map(StagedOutput::new).transpose()?;
        execute(connection, job, staged, true).await
    }

    #[tokio::test]
    async fn reports_windows_worker_startup_diagnostics() {
        let error = "A connection attempt failed.\r\nError code: Wsl/Service/WSAETIMEDOUT";
        let buffer: Vec<_> = error.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let diagnostic = worker_ready(&mut buffer.as_slice()).await.unwrap_err();
        assert!(diagnostic.to_string().contains("Wsl/Service/WSAETIMEDOUT"));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn admits_only_matching_amd_and_intel_gpu_runtime_fixtures() {
        use std::os::unix::fs::PermissionsExt;

        for (vendor, tool, visible, unsuitable) in [
            (
                "amd",
                "rocminfo",
                "Agent 2\n  Name: gfx1100\n  Vendor Name: AMD\n  Device Type: GPU",
                "Agent 1\n  Name: AMD Ryzen\n  Device Type: CPU",
            ),
            (
                "intel",
                "sycl-ls",
                "[level_zero:gpu:0] Intel(R) Level-Zero, Intel(R) UHD Graphics",
                "[opencl:gpu:0] Intel(R) OpenCL Graphics\n[level_zero:gpu:1] Other Vendor, Other GPU",
            ),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path();
            let tool_path = root.join(tool);
            let inherited = std::env::var_os("PATH").unwrap_or_default();
            let path = std::env::join_paths(
                std::iter::once(root.to_path_buf()).chain(std::env::split_paths(&inherited)),
            )
            .unwrap();
            let launch = || {
                let mut command = worker(root);
                command.env("PATH", &path);
                command
            };
            let probe_output = |output: &str| {
                fs::write(
                    &tool_path,
                    format!("#!/bin/sh\ncat <<'FIXTURE'\n{output}\nFIXTURE\n"),
                )
                .unwrap();
                fs::set_permissions(&tool_path, fs::Permissions::from_mode(0o700)).unwrap();
            };
            let requirements = Requirements {
                gpu: Some(vendor.into()),
                ..Requirements::default()
            };
            let command = ["python3".into(), "-c".into(), "raise SystemExit(0)".into()];
            let job = Request {
                version: 2,
                command: Some(&command),
                requirements: &requirements,
                timeout_secs: 3,
                repeat: 1,
                cache: false,
                inputs: &[],
                outputs: &[],
            };

            probe_output(visible);
            assert_eq!(execute_test(launch(), &job, None).await.unwrap(), 0);
            let profile = Request {
                command: None,
                ..job
            };
            let (_, tag, data) = connect(launch(), &profile).await.unwrap();
            assert_eq!(tag, b'P');
            let report: serde_json::Value = serde_json::from_slice(&data).unwrap();
            assert_eq!(report["gpu_runtimes"][vendor]["available"], true);

            let with_vram = Requirements {
                gpu: Some(vendor.into()),
                min_vram_mib: Some(1),
                ..Requirements::default()
            };
            let vram_job = Request {
                requirements: &with_vram,
                ..job
            };
            let (_, tag, data) = connect(launch(), &vram_job).await.unwrap();
            assert_eq!(tag, b'R');
            assert!(serde_json::from_slice::<String>(&data)
                .unwrap()
                .contains("--min-vram-mib"));

            probe_output(unsuitable);
            let (_, tag, data) = connect(launch(), &job).await.unwrap();
            assert_eq!(tag, b'R');
            assert!(serde_json::from_slice::<String>(&data)
                .unwrap()
                .contains("no visible"));
        }
    }

    #[tokio::test]
    async fn executes_any_argv_with_tracked_edits_and_returns_a_verified_file() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        git(root, &["init", "-q"]);
        fs::write(root.join("input.txt"), b"index").unwrap();
        git(root, &["add", "input.txt"]);
        fs::write(root.join("input.txt"), b"working copy").unwrap();
        fs::write(root.join("untracked.txt"), b"private").unwrap();
        let inputs = files::collect(Some(root), &[]).unwrap();
        assert_eq!(inputs.len(), 1);
        let command = [
            "python3".into(),
            "-c".into(),
            "import sys; from pathlib import Path; p = Path('input.txt'); Path('result').write_bytes(p.read_bytes() + b'|' + sys.argv[1].encode()); p.write_bytes(b'edited on worker')".into(),
            "a quote ' and space &".into(),
        ];
        let outputs = ["result".into()];
        let job = Request {
            version: 2,
            command: Some(&command),
            requirements: &Requirements::default(),
            timeout_secs: 3,
            repeat: 1,
            cache: true,
            inputs: &inputs,
            outputs: &outputs,
        };
        for name in ["out-cold", "out-warm"] {
            let destination = root.join(name);
            assert_eq!(
                execute_test(worker(root), &job, Some(&destination))
                    .await
                    .unwrap(),
                0
            );
            assert_eq!(
                fs::read(destination.join("result")).unwrap(),
                b"working copy|a quote ' and space &"
            );
            if name == "out-cold" {
                assert_eq!(fs::read(root.join("input.txt")).unwrap(), b"working copy");
                fs::write(
                    root.join("input.txt"),
                    b"new contents with a different length",
                )
                .unwrap();
            }
        }
        let stored = root.join("cache/memlink/inputs-v1").join(&inputs[0].sha256);
        assert_eq!(fs::read(stored).unwrap(), b"working copy");
        assert_eq!(
            fs::read(root.join("input.txt")).unwrap(),
            b"new contents with a different length"
        );
        assert_eq!(
            StagedOutput::new(&root.join("out-cold"))
                .err()
                .unwrap()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
    }

    #[tokio::test]
    async fn repeats_in_one_workspace_and_only_returns_files_on_success() {
        let temp = tempfile::tempdir().unwrap();
        let outputs = ["result".into()];
        for (fail_at, expected) in [("0", 0), ("2", 37)] {
            let command = [
                "python3".into(),
                "-c".into(),
                "import sys; from pathlib import Path; p = Path('result'); data = (p.read_bytes() if p.exists() else b'') + b'x'; p.write_bytes(data); sys.exit(37 if len(data) == int(sys.argv[1]) else 0)".into(),
                fail_at.into(),
            ];
            let job = Request {
                version: 2,
                command: Some(&command),
                requirements: &Requirements::default(),
                timeout_secs: 3,
                repeat: 3,
                cache: false,
                inputs: &[],
                outputs: &outputs,
            };
            let destination = temp.path().join(fail_at);
            let code = execute_test(worker(temp.path()), &job, Some(&destination))
                .await
                .unwrap();
            assert_eq!(code, expected);
            if code == 0 {
                assert_eq!(fs::read(destination.join("result")).unwrap(), b"xxx");
            } else {
                assert!(!destination.exists());
            }
        }
    }

    #[tokio::test]
    async fn preserves_exit_status_and_applies_a_shared_deadline() {
        let temp = tempfile::tempdir().unwrap();
        let inputs = [];
        let outputs = [];
        for (command, repeat, expected) in [
            ("raise SystemExit(37)", 1, 37),
            ("import time; time.sleep(10)", 1, 124),
            ("import time; time.sleep(0.7)", 2, 124),
        ] {
            let command = ["python3".into(), "-c".into(), command.into()];
            let job = Request {
                version: 2,
                command: Some(&command),
                requirements: &Requirements::default(),
                timeout_secs: 1,
                repeat,
                cache: false,
                inputs: &inputs,
                outputs: &outputs,
            };
            let code = timeout(
                Duration::from_secs(4),
                execute_test(worker(temp.path()), &job, None),
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(code, expected);
        }
    }

    #[tokio::test]
    async fn refuses_artifacts_outside_the_job() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("outside"), b"private").unwrap();
        let command = [
            "python3".into(),
            "-c".into(),
            "import os,sys; os.symlink(sys.argv[1], 'result')".into(),
            temp.path().join("outside").to_str().unwrap().into(),
        ];
        let outputs = ["result".into()];
        let job = Request {
            version: 2,
            command: Some(&command),
            requirements: &Requirements::default(),
            timeout_secs: 3,
            repeat: 1,
            cache: false,
            inputs: &[],
            outputs: &outputs,
        };
        let destination = temp.path().join("out");
        assert!(execute_test(worker(temp.path()), &job, Some(&destination))
            .await
            .is_err());
        assert!(!destination.exists());
    }

    #[tokio::test]
    async fn unselected_worker_does_not_start_a_job_without_inputs() {
        let temp = tempfile::tempdir().unwrap();
        let marker = temp.path().join("ran");
        let command = ["touch".into(), marker.to_str().unwrap().into()];
        let job = Request {
            version: 2,
            command: Some(&command),
            requirements: &Requirements::default(),
            timeout_secs: 1,
            repeat: 1,
            cache: false,
            inputs: &[],
            outputs: &[],
        };
        let (connection, tag, _) = connect(worker(temp.path()), &job).await.unwrap();
        assert_eq!(tag, b'S');
        let Connection {
            mut child,
            input,
            output: _,
        } = connection;
        drop(input);
        assert!(child.wait().await.unwrap().success());
        assert!(!marker.exists());
    }
}
