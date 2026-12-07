//! Shared bookkeeping for commands that act on many venvs at once.
use anyhow::bail;

/// Collects the failures of a bulk command, so they can be reported as one error.
#[derive(Debug, Default)]
pub struct Failures(Vec<String>);

impl Failures {
    pub fn record(
        &mut self,
        venv_name: &str,
        err: &anyhow::Error,
    ) {
        self.0.push(format!("- {venv_name}: {err:#}"));
    }

    /// `Ok` if nothing failed, else one error listing each failed venv.
    /// `verb` completes "Could not {verb} 2 of 5 venvs".
    pub fn into_result(
        self,
        verb: &str,
        total: usize,
    ) -> anyhow::Result<()> {
        if self.0.is_empty() {
            return Ok(());
        }

        let noun = if total == 1 { "venv" } else { "venvs" };
        bail!(
            "Could not {verb} {} of {total} {noun}:\n{}",
            self.0.len(),
            self.0.join("\n")
        )
    }
}
