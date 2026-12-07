use crate::cli::{CreateOptions, Process};
use crate::helpers::WentWrong;
use crate::metadata::{Metadata, get_venv_dir};
use crate::venv::{activate_venv, create_venv_raw};
use owo_colors::OwoColorize;

pub async fn create(
    name: &str,
    python: Option<&str>,
    seed: bool,
    force: bool,
) -> anyhow::Result<String> {
    let venv_path = get_venv_dir().join(name);

    create_venv_raw(&venv_path, python, force, seed).await?;
    let venv = activate_venv(&venv_path).await?;

    let mut metadata = Metadata::new(name);
    // install spec should be empty to indicate bare create!
    metadata.install_spec = String::new();
    metadata.fill_python(&venv);

    metadata.save(&venv_path).await?;

    Ok(format!("🏗️ Successfully created '{}'!", name.green()))
}

impl Process for CreateOptions {
    async fn process(self) -> anyhow::Result<i32> {
        let msg = create(
            &self.venv_name,
            self.python.as_deref(),
            !self.no_seed,
            self.force,
        )
        .await
        .went_wrong(format_args!("create '{}'", self.venv_name))?;
        println!("{msg}");
        Ok(0)
    }
}
