use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;
use sha2::{Digest, Sha256};

use super::{invalid, MAX_BYTES, MAX_FILES};

#[derive(Serialize)]
pub(super) struct Input {
    pub path: String,
    pub size: u64,
    pub sha256: String,
    executable: bool,
    #[serde(skip)]
    pub source: PathBuf,
}

pub(super) fn collect(workspace: Option<&Path>, extra: &[String]) -> io::Result<Vec<Input>> {
    let root = fs::canonicalize(workspace.unwrap_or_else(|| Path::new(".")))?;
    let mut paths = match workspace {
        Some(_) => tracked_files(&root)?,
        None => BTreeMap::new(),
    };
    for path in extra {
        paths.entry(relative(path)?).or_insert(false);
    }
    if paths.len() > MAX_FILES {
        return Err(invalid("too many input files"));
    }
    validate_paths(paths.keys().map(String::as_str))?;

    let mut inputs = Vec::new();
    let mut total = 0u64;
    for (path, executable) in paths {
        let source = match fs::canonicalize(root.join(&path)) {
            Ok(source) => source,
            Err(error)
                if error.kind() == io::ErrorKind::NotFound
                    && workspace.is_some()
                    && !extra.iter().any(|item| item.replace('\\', "/") == path) =>
            {
                continue;
            }
            Err(error) => {
                return Err(io::Error::new(
                    error.kind(),
                    format!("input {path}: {error}"),
                ))
            }
        };
        let metadata = source.metadata()?;
        if !source.starts_with(&root) || !metadata.is_file() {
            return Err(invalid(format!(
                "input is outside the workspace or not a regular file: {path}"
            )));
        }
        let size = metadata.len();
        total = total
            .checked_add(size)
            .filter(|size| *size <= MAX_BYTES)
            .ok_or_else(|| invalid("input bytes exceed the per-job limit"))?;
        let (read, sha256) = digest_reader(File::open(&source)?.take(size + 1))?;
        if read != size {
            return Err(invalid(format!(
                "input changed while preparing the job: {path}"
            )));
        }
        inputs.push(Input {
            path,
            size,
            sha256,
            executable,
            source,
        });
    }
    Ok(inputs)
}

fn tracked_files(root: &Path) -> io::Result<BTreeMap<String, bool>> {
    let prefix = git(root, &["rev-parse", "--show-prefix"])?;
    if !prefix.trim().is_empty() {
        return Err(invalid("--workspace must name a Git worktree root"));
    }
    let listed = git(root, &["ls-files", "--cached", "--stage", "-z"])?;
    let mut files = BTreeMap::new();
    for entry in listed.split_terminator('\0') {
        let (metadata, path) = entry
            .split_once('\t')
            .ok_or_else(|| invalid("invalid Git index entry"))?;
        let mut fields = metadata.split_ascii_whitespace();
        let mode = fields.next();
        let stage = fields.nth(1);
        if stage != Some("0") || !matches!(mode, Some("100644" | "100755")) {
            return Err(invalid(format!(
                "resolve unmerged entries, symlinks or submodules before syncing: {path}"
            )));
        }
        let path = relative(path)?;
        let name = path
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if name == ".secrets"
            || name == ".env"
            || (name.starts_with(".env.") && !name.ends_with(".example"))
        {
            continue;
        }
        files.insert(path, mode == Some("100755"));
    }
    Ok(files)
}

fn git(root: &Path, args: &[&str]) -> io::Result<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()?;
    if !output.status.success() {
        return Err(invalid(format!(
            "Git could not read the workspace: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    String::from_utf8(output.stdout)
        .map_err(|_| invalid("workspace contains a non-UTF-8 file name"))
}

pub(super) fn relative(value: &str) -> io::Result<String> {
    let path = value.replace('\\', "/");
    let bad_component = |part: &str| {
        let stem = part.split('.').next().unwrap_or("").to_ascii_uppercase();
        part.is_empty()
            || matches!(part, "." | "..")
            || part.eq_ignore_ascii_case(".git")
            || part.ends_with(['.', ' '])
            || part
                .chars()
                .any(|c| c.is_control() || ":*?\"<>|".contains(c))
            || matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || (stem.len() == 4
                && (stem.starts_with("COM") || stem.starts_with("LPT"))
                && stem.as_bytes()[3].is_ascii_digit())
    };
    if path.len() > 1024 || path.split('/').any(bad_component) {
        return Err(invalid(format!(
            "use a portable workspace-relative file path: {value:?}"
        )));
    }
    Ok(path)
}

pub(super) fn validate_paths<'a>(paths: impl IntoIterator<Item = &'a str>) -> io::Result<()> {
    let mut unique = BTreeSet::new();
    for path in paths {
        if !unique.insert(path.to_lowercase()) {
            return Err(invalid(format!(
                "duplicate or case-conflicting file path: {path}"
            )));
        }
    }
    for path in &unique {
        for (separator, _) in path.match_indices('/') {
            if unique.contains(&path[..separator]) {
                return Err(invalid("a file path is also used as a directory"));
            }
        }
    }
    Ok(())
}

pub(super) fn digest_reader(mut reader: impl Read) -> io::Result<(u64, String)> {
    let mut digest = Sha256::new();
    let mut size = 0;
    let mut chunk = [0; 64 * 1024];
    loop {
        let n = reader.read(&mut chunk)?;
        if n == 0 {
            return Ok((size, format!("{:x}", digest.finalize())));
        }
        size += n as u64;
        digest.update(&chunk[..n]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_relative_paths_and_rejects_escapes() {
        assert_eq!(relative("src\\main.rs").unwrap(), "src/main.rs");
        for path in [
            "",
            "../other",
            "/tmp/other",
            "C:\\Windows",
            "file:ads",
            ".git/config",
            "aux.txt",
            "foo//bar",
        ] {
            assert!(relative(path).is_err(), "{path:?}");
        }
        assert!(validate_paths(["out", "out/artifact"]).is_err());
        assert!(validate_paths(["result", "Result"]).is_err());
    }
}
