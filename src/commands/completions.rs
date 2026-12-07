use crate::cli::{CompletionsOptions, Process};
use crate::helpers::WentWrong;
use anyhow::bail;

use crate::shell::{SupportedShell, run_if_supported_shell_else_warn, unsupported_shell_message};
use owo_colors::OwoColorize;

pub async fn completions(install: bool) -> anyhow::Result<i32> {
    let shell = SupportedShell::detect();
    let shell_code = format!(r#"eval "$(uvenv --generate={} completions)""#, shell.name());
    let Some(rc_file) = shell.rc_file() else {
        bail!("{}", unsupported_shell_message());
    };

    if install {
        // you probably want `uvenv setup` but keep this for legacy.
        shell.add_to_rcfile(&shell_code, true).await?;
        Ok(0)
    } else {
        Ok(run_if_supported_shell_else_warn(|_shell| {
            eprintln!(
                "Tip: place this line in your {} or run '{}' to do this automatically!",
                format!("~/{rc_file}").blue(),
                "uvenv setup".green()
            );
            println!("{shell_code}");
            Some(0)
        })
        .unwrap_or(1))
    }
}

impl Process for CompletionsOptions {
    async fn process(self) -> anyhow::Result<i32> {
        let action = if self.install {
            "install completions"
        } else {
            "generate completions"
        };
        completions(self.install).await.went_wrong(action)
    }
}
