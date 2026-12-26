//! Child processes with a hard deadline and bounded output.

use crate::error::{QuotumError, Result};
use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const OUTPUT_LIMIT: u64 = 1_048_576;

pub(crate) struct Output {
    pub success: bool,
    pub stdout: Vec<u8>,
    pub stderr_empty: bool,
}

fn drain(stream: Option<std::process::ChildStdout>) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut out = Vec::new();
        if let Some(stream) = stream
            && stream.take(OUTPUT_LIMIT).read_to_end(&mut out).is_err()
        {
            out.clear(); // half an answer is no answer
        }
        out
    })
}

fn drain_stderr(stream: Option<std::process::ChildStderr>) -> std::thread::JoinHandle<bool> {
    std::thread::spawn(move || {
        let Some(mut stream) = stream else {
            return true;
        };
        let mut buf = [0u8; 4096];
        let mut empty = true;
        loop {
            match stream.read(&mut buf) {
                Ok(0) | Err(_) => return empty,
                Ok(_) => empty = false,
            }
        }
    })
}

/// stdin is closed; stdout and stderr are read on their own threads so a
/// chatty child cannot fill a pipe and hang us. stderr is discarded after
/// noting whether anything was written.
pub(crate) fn run(command: &mut Command, timeout: Duration) -> Result<Output> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| QuotumError::Command("could not start"))?;
    let stdout = drain(child.stdout.take());
    let stderr_empty = drain_stderr(child.stderr.take());
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() < timeout => std::thread::sleep(Duration::from_millis(25)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(QuotumError::Command("timed out"));
            }
            Err(_) => return Err(QuotumError::Command("wait failed")),
        }
    };
    let readers_failed = QuotumError::Command("output reader failed");
    let (Ok(stdout), Ok(stderr_empty)) = (stdout.join(), stderr_empty.join()) else {
        return Err(readers_failed);
    };
    Ok(Output {
        success: status.success(),
        stdout,
        stderr_empty,
    })
}

/// First executable named `name` on PATH outside `skip_dirs_containing`.
pub(crate) fn find_binary(name: &str, skip_dirs_containing: &[&str]) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    std::env::var_os("PATH")?
        .to_string_lossy()
        .split(':')
        .filter(|dir| !dir.is_empty() && !skip_dirs_containing.iter().any(|s| dir.contains(s)))
        .map(|dir| std::path::Path::new(dir).join(name))
        .find(|p| {
            std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}
