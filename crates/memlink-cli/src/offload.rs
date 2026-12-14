use std::io;
use std::process::ExitCode;
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::time::timeout;

use crate::cli::{DockerRunArgs, DockerTarget};
use crate::ssh;

const SSH_OVERHEAD: Duration = Duration::from_secs(30);
const JOB_SCRIPT: &str = include_str!("docker_job.sh");

pub(crate) async fn check(target: DockerTarget) -> io::Result<ExitCode> {
    execute(target, "check", &[], SSH_OVERHEAD).await
}

pub(crate) async fn run(job: DockerRunArgs) -> io::Result<ExitCode> {
    let deadline = Duration::from_secs(job.timeout_secs.into()) + SSH_OVERHEAD;
    let mut arguments = vec![
        job.cpus.to_string(),
        job.memory_mib.to_string(),
        job.timeout_secs.to_string(),
        job.image,
    ];
    arguments.extend(job.command);
    execute(job.target, "run", &arguments, deadline).await
}

async fn execute(
    target: DockerTarget,
    operation: &str,
    args: &[String],
    deadline: Duration,
) -> io::Result<ExitCode> {
    let sudo = if target.sudo_docker { "sudo" } else { "user" };
    let arguments = [operation, sudo]
        .into_iter()
        .chain(args.iter().map(String::as_str));
    let script = format!("{}\n{JOB_SCRIPT}", argument_line(arguments));

    let mut child = ssh::command(&target.ssh, target.wsl.as_deref(), "bash -s")?.spawn()?;
    let mut input = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("SSH stdin unavailable"))?;
    let status = timeout(deadline, async {
        if let Err(error) = input.write_all(script.as_bytes()).await {
            if error.kind() != io::ErrorKind::BrokenPipe {
                return Err(error);
            }
        }
        drop(input);
        child.wait().await
    })
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "SSH command deadline expired"))??;

    Ok(ssh::exit_code(status))
}

fn argument_line<'a>(args: impl IntoIterator<Item = &'a str>) -> String {
    let mut line = String::from("set --");
    for arg in args {
        line.push_str(" '");
        line.push_str(&arg.replace('\'', "'\\''"));
        line.push('\'');
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn bash_receives_exact_arguments_as_data() {
        let arguments = [
            "",
            "two words",
            "single'quote",
            "\"`$HOME`&*%!",
            "two\nlines",
        ];
        let script = format!("{}\nprintf '%s\\0' \"$@\"\n", argument_line(arguments));
        let result = std::process::Command::new("bash")
            .args(["-c", &script])
            .output()
            .unwrap();
        assert!(result.status.success());
        let expected = arguments
            .iter()
            .flat_map(|text| text.bytes().chain([0]))
            .collect::<Vec<_>>();
        assert_eq!(result.stdout, expected);
    }
}
