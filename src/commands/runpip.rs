use crate::helpers::WentWrong;
use crate::{
    cli::{Process, RunpipOptions},
    cmd::run_print_output,
    venv::{setup_environ_from_requirement, venv_script},
};

pub async fn runpip(
    venv_name: &str,
    pip_args: &[String],
) -> anyhow::Result<i32> {
    let (_, env) = setup_environ_from_requirement(venv_name).await?;

    let script = venv_script(&env, "pip");

    run_print_output(script, pip_args).await
}

impl Process for RunpipOptions {
    async fn process(self) -> anyhow::Result<i32> {
        runpip(&self.venv, &self.pip_args)
            .await
            .went_wrong(format_args!("run pip in '{}'", self.venv))
    }
}
