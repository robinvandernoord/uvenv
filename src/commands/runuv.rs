use crate::helpers::WentWrong;
use crate::{
    cli::{Process, RunuvOptions},
    uv::uv_with_output,
    venv::setup_environ_from_requirement,
};

pub async fn runuv(
    venv_name: &str,
    uv_args: &[String],
) -> anyhow::Result<i32> {
    setup_environ_from_requirement(venv_name).await?;

    uv_with_output(uv_args).await
}

impl Process for RunuvOptions {
    async fn process(self) -> anyhow::Result<i32> {
        runuv(&self.venv, &self.uv_args)
            .await
            .went_wrong(format_args!("run uv in '{}'", self.venv))
    }
}
