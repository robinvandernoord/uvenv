use crate::cli::{Process, ReinstallAllOptions};
use crate::commands::bulk::Failures;
use crate::commands::list::list_packages;
use crate::commands::reinstall::reinstall;
use crate::metadata::LoadMetadataConfig;

pub async fn reinstall_all(
    python: Option<&str>,
    force: bool,
    without_injected: bool,
    no_cache: bool,
    editable: bool,
    venv_names: &[String],
) -> anyhow::Result<()> {
    let packages = list_packages(&LoadMetadataConfig::none(), Some(venv_names), None).await?;
    let total = packages.len();
    let mut failures = Failures::default();

    for meta in packages {
        match reinstall(
            &meta.name,
            python,
            force,
            !without_injected,
            no_cache,
            editable,
        )
        .await
        {
            Ok(msg) => {
                println!("{msg}");
            },
            Err(err) => failures.record(&meta.name, &err),
        }
    }

    failures.into_result("reinstall", total)
}

impl Process for ReinstallAllOptions {
    async fn process(self) -> anyhow::Result<i32> {
        reinstall_all(
            self.python.as_deref(),
            self.force,
            self.without_injected,
            self.no_cache,
            self.editable,
            &self.venv_names,
        )
        .await?;
        Ok(0)
    }
}
