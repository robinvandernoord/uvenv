use crate::cli::{Process, UninstallAllOptions};
use crate::commands::bulk::Failures;
use crate::commands::list::list_packages;
use crate::commands::uninstall::uninstall_package;
use crate::metadata::LoadMetadataConfig;

pub async fn uninstall_all(
    force: bool,
    venv_names: &[String],
) -> anyhow::Result<()> {
    let packages = list_packages(&LoadMetadataConfig::none(), Some(venv_names), None).await?;
    let total = packages.len();
    let mut failures = Failures::default();

    for meta in packages {
        match uninstall_package(&meta.name, force).await {
            Ok(msg) => {
                println!("{msg}");
            },
            Err(err) => failures.record(&meta.name, &err),
        }
    }

    failures.into_result("uninstall", total)
}

impl Process for UninstallAllOptions {
    async fn process(self) -> anyhow::Result<i32> {
        uninstall_all(self.force, &self.venv_names).await?;
        Ok(0)
    }
}
