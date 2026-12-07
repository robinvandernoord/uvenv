use crate::cli::{Process, SelfMigrateOptions};
use crate::commands::reinstall_all::reinstall_all;
use crate::metadata::get_work_dir;
use anyhow::{Context, bail};
use owo_colors::OwoColorize;
use tokio::fs::rename;

async fn migrate_uvx_directory() -> anyhow::Result<()> {
    eprintln!(
        "Moving {} to {}.",
        "~/.local/uvx".yellow(),
        "~/.local/uvenv".green()
    );

    let workdir = get_work_dir();
    let old_workdir = workdir
        .parent()
        .with_context(|| format!("'{}' has no parent directory", workdir.display()))?
        .join("uvx");

    rename(&old_workdir, &workdir).await.with_context(|| {
        format!(
            "Could not move '{}' to '{}'",
            old_workdir.display(),
            workdir.display()
        )
    })?;

    Ok(())
}

impl Process for SelfMigrateOptions {
    async fn process(self) -> anyhow::Result<i32> {
        let mut failures = Vec::new();

        // move uvx directory:
        // note: this leads to invalid venvs, since the python symlinks are now incorrect.
        // also the ~/.local/bin symlinks will be broken.
        // `reinstall_all` fixes both of those issues.
        if let Err(err) = migrate_uvx_directory().await {
            failures.push(format!("{err:#}"));
        }

        // reinstall to setup proper symlinks etc:
        if let Err(err) = reinstall_all(None, true, false, false, false, &[]).await {
            failures.push(format!("{err:#}"));
        }

        if failures.is_empty() {
            Ok(0)
        } else {
            bail!(
                "Migration from uvx to uvenv may be incomplete:\n{}",
                failures.join("\n")
            )
        }
    }
}
