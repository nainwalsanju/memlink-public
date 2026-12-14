use std::io;
use std::process::{ExitCode, ExitStatus, Stdio};

use tokio::process::Command;

pub(crate) fn command(target: &str, wsl: Option<&str>, worker: &str) -> io::Result<Command> {
    let remote = remote_command(target, wsl, worker)?;
    let mut ssh = Command::new("ssh");
    ssh.args([
        "-T",
        "-o",
        "BatchMode=yes",
        "-o",
        "StrictHostKeyChecking=yes",
        "-o",
        "ConnectTimeout=8",
        "-o",
        "ServerAliveInterval=5",
        "-o",
        "ServerAliveCountMax=2",
        "-o",
        "ClearAllForwardings=yes",
        "-o",
        "ForwardAgent=no",
        "-o",
        "PermitLocalCommand=no",
        "--",
    ])
    .arg(target)
    .arg(remote)
    .stdin(Stdio::piped())
    .kill_on_drop(true);
    Ok(ssh)
}

pub(crate) fn exit_code(status: ExitStatus) -> ExitCode {
    ExitCode::from(
        status
            .code()
            .and_then(|code| u8::try_from(code).ok())
            .unwrap_or(1),
    )
}

fn remote_command(target: &str, wsl: Option<&str>, worker: &str) -> io::Result<String> {
    let valid = match target.split_once('@') {
        Some((user, host)) => safe_name(user) && safe_name(host),
        None => safe_name(target),
    };
    if !valid {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "use an SSH alias or user@host",
        ));
    }
    match wsl {
        Some(name) if safe_name(name) => Ok(format!("wsl -d {name} -e {worker}")),
        Some(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid WSL distribution name",
        )),
        None => Ok(worker.into()),
    }
}

pub(crate) fn safe_name(name: &str) -> bool {
    name.as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_ssh_destination_and_wsl_command() {
        assert_eq!(
            remote_command("builder@workstation.local", Some("Ubuntu-26.04"), "bash -s").unwrap(),
            "wsl -d Ubuntu-26.04 -e bash -s"
        );
        assert!(remote_command("builder", Some("Ubuntu & other"), "bash -s").is_err());
        for bad in ["-F", "builder@", "a@b@c", "a b", "host/name"] {
            assert!(remote_command(bad, None, "bash -s").is_err());
        }
    }
}
