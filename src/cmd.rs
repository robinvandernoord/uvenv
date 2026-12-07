use anyhow::{Context, anyhow};
use std::env;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Output, Stdio};

use tokio::fs::canonicalize;
use tokio::process::Command;

pub async fn find_sibling(name: &str) -> Option<PathBuf> {
    let Ok(binary_path) = &env::current_exe() else {
        return None;
    };

    let Ok(real_path) = canonicalize(&binary_path).await else {
        return None;
    };

    let parent = real_path.parent()?;
    // resolve symlinks etc:

    let binary = parent.join(name);

    // .then(|| binary) is the same:
    binary.exists().then_some(binary) // else None
}

pub async fn run_print_output<S1: AsRef<OsStr>, S2: AsRef<OsStr>>(
    command: S1,
    args: &[S2],
) -> anyhow::Result<i32> {
    let name = program_name(&command);
    let mut cmd = Command::new(command);
    cmd.args(args);
    cmd.stdout(Stdio::inherit());
    cmd.stderr(Stdio::inherit());
    let code = cmd
        .status()
        .await
        .with_context(|| format!("Could not start '{name}'"))?;

    Ok(code.code().unwrap_or(-1))
}

/// The program's file name, for error messages.
/// Arguments are left out on purpose: they can hold secrets, such as an index URL with credentials.
fn program_name<S: AsRef<OsStr>>(command: S) -> String {
    let path = Path::new(command.as_ref());
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// Explain why a finished command did not succeed.
fn command_failed(
    label: &str,
    status: ExitStatus,
    stderr: &[u8],
) -> anyhow::Error {
    let stderr_text = String::from_utf8_lossy(stderr);
    let output = stderr_text.trim();

    match (status.code(), output.is_empty()) {
        (Some(code), true) => {
            anyhow!("'{label}' failed with exit code {code} and printed no error output")
        },
        (Some(code), false) => anyhow!("'{label}' failed with exit code {code}: {output}"),
        (None, true) => anyhow!("'{label}' was terminated by a signal"),
        (None, false) => anyhow!("'{label}' was terminated by a signal: {output}"),
    }
}

/// Run `cmd` to completion and return its output if it succeeded.
async fn checked_output(
    cmd: &mut Command,
    label: &str,
) -> anyhow::Result<Output> {
    let output = cmd
        .output()
        .await
        .with_context(|| format!("Could not start '{label}'"))?;

    if output.status.success() {
        Ok(output)
    } else {
        Err(command_failed(label, output.status, &output.stderr))
    }
}

/// Run a command and return what it wrote to stdout.
///
/// `label` names the command in error messages (e.g. "pip freeze");
/// without it, only the program name is used.
pub async fn run_get_output<S1: AsRef<OsStr>, S2: AsRef<OsStr>>(
    command: S1,
    args: &[S2],
    label: Option<String>,
) -> anyhow::Result<String> {
    let name = label.unwrap_or_else(|| program_name(&command));
    let output = checked_output(Command::new(command).args(args), &name).await?;

    Ok(String::from_utf8(output.stdout).unwrap_or_default())
}

/// Run a command and wait for it.
///
/// `label` names the command in error messages (e.g. "uv pip install");
/// without it, only the program name is used.
pub async fn run<S1: AsRef<OsStr>, S2: AsRef<OsStr>>(
    script: S1,
    args: &[S2],
    label: Option<String>,
) -> anyhow::Result<bool> {
    run_with_env(script, args, &[], label).await
}

/// Like `run`, with extra environment variables for the child process.
pub async fn run_with_env<S1: AsRef<OsStr>, S2: AsRef<OsStr>>(
    script: S1,
    args: &[S2],
    envs: &[(&str, &str)],
    label: Option<String>,
) -> anyhow::Result<bool> {
    let name = label.unwrap_or_else(|| program_name(&script));
    checked_output(
        Command::new(script).args(args).envs(envs.iter().copied()),
        &name,
    )
    .await?;

    Ok(true)
}
