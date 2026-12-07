//! `uvenv set`: update settings in `config.toml` per package or globally.

use anyhow::bail;
use owo_colors::OwoColorize;

use crate::cli::{Process, SetOptions};
use crate::config::{Config, config_path, lock_config, normalize_name, parse_switch};
use crate::metadata::venv_path;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    Global,
    Package(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Setting {
    DeepUpgrade(bool),
}

const KEYS: &str = "deep-upgrade";

fn parse_args(
    global: bool,
    args: &[String],
) -> anyhow::Result<(Target, Setting)> {
    let (target, key, value) = match (global, args) {
        (true, [key, value]) => (Target::Global, key, value),
        (false, [package, key, value]) => (Target::Package(package.clone()), key, value),
        (true, _) => bail!("Use `uvenv set --global <KEY> <VALUE>` (omit the package name)."),
        (false, _) => bail!(
            "Use `uvenv set <PACKAGE> <KEY> <VALUE>`, or `uvenv set --global <KEY> <VALUE>` for all packages."
        ),
    };

    let setting = match key.as_str() {
        "deep-upgrade" | "deep_upgrade" => {
            let Some(on) = parse_switch(value) else {
                bail!("Invalid value '{value}' for {key}; use on or off.");
            };
            Setting::DeepUpgrade(on)
        },
        _ => bail!("Unknown setting '{key}'; known settings: {KEYS}."),
    };

    Ok((target, setting))
}

const fn on_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

impl Process for SetOptions {
    async fn process(self) -> anyhow::Result<i32> {
        let (target, setting) = parse_args(self.global, &self.args)?;

        let path = config_path();
        let _lock = lock_config(&path)?;
        // Fail instead of overwriting an unreadable or invalid config file.
        let mut config = Config::load_from(&path)?;

        let Setting::DeepUpgrade(on) = setting;
        let msg = match &target {
            Target::Global => {
                config.deep_upgrade.set_global(on);
                format!(
                    "deep-upgrade is now {} for all packages.",
                    on_off(on).green()
                )
            },
            Target::Package(package) => {
                let name = normalize_name(package);
                if !venv_path(&name).exists() {
                    bail!(
                        "No virtualenv for '{}'. Run `uvenv list` to see installed packages.",
                        package.yellow()
                    );
                }
                config.deep_upgrade.set_package(&name, on);
                format!(
                    "deep-upgrade is now {} for '{}'.",
                    on_off(on).green(),
                    name.green()
                )
            },
        };

        config.save_to(&path)?;

        println!("⚙️  {msg}");
        println!(
            "   deep-upgrade: {} ({})",
            config.deep_upgrade.describe().cyan(),
            path.display()
        );
        if let Some(warning) = config.deep_upgrade.warning() {
            eprintln!("{} {warning}", "Warning:".yellow());
        }

        Ok(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn arguments_are_package_key_value_or_global_key_value() {
        assert_eq!(
            parse_args(false, &args(&["edwh", "deep-upgrade", "on"])).expect("valid"),
            (Target::Package("edwh".into()), Setting::DeepUpgrade(true))
        );
        assert_eq!(
            parse_args(true, &args(&["deep-upgrade", "off"])).expect("valid"),
            (Target::Global, Setting::DeepUpgrade(false))
        );
        let _ = parse_args(false, &args(&["deep-upgrade", "on"])).expect_err("invalid");
        let _ = parse_args(true, &args(&["edwh", "deep-upgrade", "on"])).expect_err("invalid");
        let _ = parse_args(false, &args(&["edwh", "deep-upgrade", "maybe"])).expect_err("invalid");
        let _ = parse_args(false, &args(&["edwh", "colour", "on"])).expect_err("invalid");
    }
}
