use crate::cli::{Process, UpgradeAllOptions};
use crate::commands::bulk::Failures;
use crate::commands::list::list_packages;
use crate::commands::upgrade::upgrade_package;
use crate::config::{DeepUpgrade, deep_flag};
use crate::metadata::LoadMetadataConfig;

pub async fn upgrade_all(
    force: bool,
    no_cache: bool,
    skip_injected: bool,
    venv_names: &[String],
    deep: &DeepUpgrade,
) -> anyhow::Result<()> {
    let packages = list_packages(&LoadMetadataConfig::none(), Some(venv_names), None).await?;
    let total = packages.len();
    let mut failures = Failures::default();

    for meta in packages {
        match upgrade_package(&meta.name, force, no_cache, skip_injected, deep).await {
            Ok(msg) => {
                println!("{msg}");
            },
            Err(err) => failures.record(&meta.name, &err),
        }
    }

    failures.into_result("upgrade", total)
}

impl Process for UpgradeAllOptions {
    async fn process(self) -> anyhow::Result<i32> {
        upgrade_all(
            self.force,
            self.no_cache,
            self.skip_injected,
            &self.venv_names,
            &DeepUpgrade::load(deep_flag(self.deep, self.no_deep)),
        )
        .await
        .map(|()| 0)
    }
}
