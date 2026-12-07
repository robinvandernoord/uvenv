//! Configuration stored in `config.toml` under uvenv's work directory
//! (`~/.local/uvenv/config.toml`).
//!
//! ```toml
//! [deep_upgrade]
//! enabled = true          # true, false, or a list like ["edwh"]
//! exclude = ["ansible"]   # only used when enabled = true
//! ```

use core::str::FromStr;
use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use owo_colors::OwoColorize;
use serde::Deserialize;
use toml_edit::{Array, DocumentMut, Item, Table, TableLike, value};
use uv_normalize::PackageName;

use crate::metadata::get_work_dir;

/// Environment variable overriding `[deep_upgrade]` for all packages.
pub const DEEP_UPGRADE_ENV: &str = "UVENV_DEEP_UPGRADE";

pub fn config_path() -> PathBuf {
    get_work_dir().join("config.toml")
}

/// Normalize a package name per PEP 503 (e.g. `Edwh_B2` -> `edwh-b2`).
pub fn normalize_name(name: &str) -> String {
    let trimmed = name.trim();
    PackageName::from_str(trimmed)
        .map_or_else(|_| trimmed.to_lowercase(), |package| package.to_string())
}

/// Parse boolean switch values (`on`/`off`, `true`/`false`, `yes`/`no`, `1`/`0`).
pub fn parse_switch(text: &str) -> Option<bool> {
    match text.trim().to_lowercase().as_str() {
        "on" | "true" | "yes" | "1" => Some(true),
        "off" | "false" | "no" | "0" => Some(false),
        _ => None,
    }
}

/// `deep_upgrade.enabled`: `true` (all packages), `false` (none), or a list of packages.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum Enabled {
    All(bool),
    Packages(BTreeSet<String>),
}

impl Default for Enabled {
    fn default() -> Self {
        Self::All(false)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DeepUpgradeConfig {
    pub enabled: Enabled,
    /// Only used with `enabled = true`.
    pub exclude: BTreeSet<String>,
}

fn contains_normalized(
    names: &BTreeSet<String>,
    name: &str,
) -> bool {
    let normalized = normalize_name(name);
    names.iter().any(|item| normalize_name(item) == normalized)
}

fn remove_normalized(
    names: &mut BTreeSet<String>,
    name: &str,
) {
    let normalized = normalize_name(name);
    names.retain(|item| normalize_name(item) != normalized);
}

impl DeepUpgradeConfig {
    /// Return whether deep upgrade is enabled for `name`.
    pub fn applies_to(
        &self,
        name: &str,
    ) -> bool {
        match &self.enabled {
            Enabled::All(enabled) => *enabled && !contains_normalized(&self.exclude, name),
            Enabled::Packages(packages) => contains_normalized(packages, name),
        }
    }

    /// Apply `uvenv set --global deep-upgrade on|off`.
    pub fn set_global(
        &mut self,
        on: bool,
    ) {
        self.enabled = Enabled::All(on);
    }

    /// Apply `uvenv set <package> deep-upgrade on|off`.
    pub fn set_package(
        &mut self,
        name: &str,
        on: bool,
    ) {
        let normalized = normalize_name(name);
        match (&mut self.enabled, on) {
            (Enabled::All(true), true) => remove_normalized(&mut self.exclude, &normalized),
            (Enabled::All(true), false) => {
                remove_normalized(&mut self.exclude, &normalized);
                self.exclude.insert(normalized);
            },
            (Enabled::All(false), true) => {
                self.enabled = Enabled::Packages(BTreeSet::from([normalized]));
            },
            (Enabled::All(false), false) => {},
            (Enabled::Packages(packages), true) => {
                remove_normalized(packages, &normalized);
                packages.insert(normalized);
            },
            (Enabled::Packages(packages), false) => {
                remove_normalized(packages, &normalized);
                if packages.is_empty() {
                    self.enabled = Enabled::All(false);
                }
            },
        }
    }

    /// Return a warning if any setting is ineffective (e.g. `exclude` without `enabled = true`).
    pub fn warning(&self) -> Option<String> {
        (!self.exclude.is_empty() && self.enabled != Enabled::All(true)).then(|| {
            "`deep_upgrade.exclude` is only used with `deep_upgrade.enabled = true`.".to_owned()
        })
    }

    pub fn describe(&self) -> String {
        let base = match &self.enabled {
            Enabled::All(true) => "on for all packages".to_owned(),
            Enabled::All(false) => "off".to_owned(),
            Enabled::Packages(packages) => format!(
                "on for {}",
                packages.iter().cloned().collect::<Vec<_>>().join(", ")
            ),
        };

        if self.enabled == Enabled::All(true) && !self.exclude.is_empty() {
            format!(
                "{base}, except {}",
                self.exclude.iter().cloned().collect::<Vec<_>>().join(", ")
            )
        } else {
            base
        }
    }
}

/// Set `key` to `item`, preserving comments and formatting on an existing entry.
fn replace_value(
    table: &mut dyn TableLike,
    key: &str,
    mut item: Item,
) {
    if let Some(existing) = table.get_mut(key) {
        if let (Some(old), Some(new)) = (existing.as_value(), item.as_value_mut()) {
            *new.decor_mut() = old.decor().clone();
        }
        *existing = item;
    } else {
        table.insert(key, item);
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Config {
    pub deep_upgrade: DeepUpgradeConfig,
}

impl Config {
    pub fn parse(text: &str) -> anyhow::Result<Self> {
        Ok(toml::from_str(text)?)
    }

    pub fn load_from(path: &Path) -> anyhow::Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text).with_context(|| format!("Invalid {}", path.display())),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(err).with_context(|| format!("Could not read {}", path.display())),
        }
    }

    pub fn load() -> anyhow::Result<Self> {
        Self::load_from(&config_path())
    }

    /// Load config, warning and falling back to defaults if the file is unreadable or invalid.
    pub fn load_or_warn() -> Self {
        Self::load().unwrap_or_else(|err| {
            eprintln!(
                "{} {err:#}; using the default settings.",
                "Warning:".yellow()
            );
            Self::default()
        })
    }

    /// Update `text` with these settings while preserving comments and formatting.
    pub fn write_into(
        &self,
        text: &str,
    ) -> anyhow::Result<String> {
        let mut doc: DocumentMut = text.parse()?;

        if !doc.contains_key("deep_upgrade") {
            doc.insert("deep_upgrade", Item::Table(Table::new()));
        }
        let Some(table) = doc
            .get_mut("deep_upgrade")
            .and_then(Item::as_table_like_mut)
        else {
            bail!("`deep_upgrade` in the config file must be a table.");
        };

        let deep = &self.deep_upgrade;
        let enabled = match &deep.enabled {
            Enabled::All(enabled) => value(*enabled),
            Enabled::Packages(packages) => value(packages.iter().collect::<Array>()),
        };
        replace_value(table, "enabled", enabled);

        if deep.exclude.is_empty() {
            table.remove("exclude");
        } else {
            replace_value(
                table,
                "exclude",
                value(deep.exclude.iter().collect::<Array>()),
            );
        }

        Ok(doc.to_string())
    }

    pub fn save_to(
        &self,
        path: &Path,
    ) -> anyhow::Result<()> {
        let current = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(err) => {
                return Err(err).with_context(|| format!("Could not read {}", path.display()));
            },
        };

        let new = self.write_into(&current)?;

        // Write to a temporary file and rename it into place so readers never see a partial write.
        // Follow symlinks (e.g. from a dotfiles repo) so the file they point to is replaced, not the link.
        let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let parent = target.parent().unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        file.write_all(new.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(&target)
            .with_context(|| format!("Could not write {}", target.display()))?;
        Ok(())
    }
}

/// Acquire an exclusive lock on the config lock file until the returned handle
/// is dropped, preventing concurrent `uvenv set` calls from overwriting each other.
pub fn lock_config(path: &Path) -> anyhow::Result<std::fs::File> {
    let lock_path = path.with_extension("toml.lock");
    if let Some(parent) = lock_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .with_context(|| format!("Could not open {}", lock_path.display()))?;
    file.lock()
        .with_context(|| format!("Could not lock {}", lock_path.display()))?;
    Ok(file)
}

/// Resolved deep-upgrade policy, checking CLI flags, then `UVENV_DEEP_UPGRADE`, then `config.toml`.
#[derive(Debug, Clone, Default)]
pub struct DeepUpgrade {
    forced: Option<bool>,
    config: DeepUpgradeConfig,
}

impl DeepUpgrade {
    /// Load policy from `flag` (`--deep`/`--no-deep`), `UVENV_DEEP_UPGRADE`, or `config.toml`.
    pub fn load(flag: Option<bool>) -> Self {
        let forced = flag.or_else(|| {
            let text = std::env::var(DEEP_UPGRADE_ENV).ok()?;
            let parsed = parse_switch(&text);
            if parsed.is_none() && !text.trim().is_empty() {
                eprintln!(
                    "{} ignoring {DEEP_UPGRADE_ENV}='{text}'; use on or off.",
                    "Warning:".yellow()
                );
            }
            parsed
        });

        let config = if forced.is_some() {
            DeepUpgradeConfig::default()
        } else {
            Config::load_or_warn().deep_upgrade
        };

        Self { forced, config }
    }

    #[cfg(test)]
    pub const fn new(
        forced: Option<bool>,
        config: DeepUpgradeConfig,
    ) -> Self {
        Self { forced, config }
    }

    pub fn applies_to(
        &self,
        name: &str,
    ) -> bool {
        self.forced.unwrap_or_else(|| self.config.applies_to(name))
    }
}

/// Combine `--deep` and `--no-deep` flags into a single optional override.
pub const fn deep_flag(
    deep: bool,
    no_deep: bool,
) -> Option<bool> {
    if deep {
        Some(true)
    } else if no_deep {
        Some(false)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(text: &str) -> DeepUpgradeConfig {
        Config::parse(text).expect("valid config").deep_upgrade
    }

    #[test]
    fn enabled_can_be_a_bool_or_a_list() {
        assert_eq!(Config::parse("").expect("valid"), Config::default());
        assert!(!config("").applies_to("edwh"));

        let all = config("[deep_upgrade]\nenabled = true\nexclude = [\"Ansible\"]\n");
        assert!(all.applies_to("edwh"));
        assert!(!all.applies_to("ansible"));

        let some = config("deep_upgrade.enabled = [\"edwh_b2\"]\n");
        assert!(some.applies_to("edwh-b2"));
        assert!(!some.applies_to("ruff"));
        assert!(!config("[deep_upgrade]\nenabled = false\n").applies_to("edwh"));
    }

    #[test]
    fn invalid_settings_are_rejected() {
        let _ = Config::parse("deep_upgrade = true").expect_err("invalid");
        let _ = Config::parse("[deep_upgrade]\nenabled = \"yes\"").expect_err("invalid");
        let _ = Config::parse("[deep_upgrade]\nenable = true").expect_err("invalid");
    }

    #[test]
    fn setting_a_package() {
        let mut deep = DeepUpgradeConfig::default();
        deep.set_package("edwh", true);
        assert_eq!(
            deep.enabled,
            Enabled::Packages(BTreeSet::from(["edwh".to_owned()]))
        );
        deep.set_package("edwh", false);
        assert_eq!(deep.enabled, Enabled::All(false));

        deep.set_global(true);
        deep.set_package("Ansible", false);
        assert!(!deep.applies_to("ansible"));
        assert!(deep.applies_to("edwh"));
        deep.set_package("ansible", true);
        assert!(deep.exclude.is_empty());

        deep.set_global(false);
        deep.set_package("ansible", false);
        assert_eq!(deep.warning(), None);
    }

    #[test]
    fn writing_keeps_comments() {
        let original = "# my settings\n[deep_upgrade]\n# which ones\nenabled = false\n";
        let mut cfg = Config::parse(original).expect("valid");
        cfg.deep_upgrade.set_package("edwh", true);
        let written = cfg.write_into(original).expect("writes");
        assert!(written.contains("# my settings"));
        assert!(written.contains("# which ones"));
        assert_eq!(Config::parse(&written).expect("valid"), cfg);

        let fresh = cfg.write_into("").expect("writes");
        assert_eq!(fresh, "[deep_upgrade]\nenabled = [\"edwh\"]\n");

        let dotted = "deep_upgrade.enabled = false\n";
        let written_dotted = cfg.write_into(dotted).expect("writes");
        assert_eq!(Config::parse(&written_dotted).expect("valid"), cfg);
    }

    #[test]
    fn flag_env_and_config_in_order() {
        let mut on_for_edwh = DeepUpgradeConfig::default();
        on_for_edwh.set_package("edwh", true);

        let policy = DeepUpgrade::new(None, on_for_edwh.clone());
        assert!(policy.applies_to("edwh"));
        assert!(!policy.applies_to("ruff"));

        assert!(DeepUpgrade::new(Some(true), on_for_edwh.clone()).applies_to("ruff"));
        assert!(!DeepUpgrade::new(Some(false), on_for_edwh).applies_to("edwh"));

        assert_eq!(deep_flag(true, false), Some(true));
        assert_eq!(deep_flag(false, true), Some(false));
        assert_eq!(deep_flag(false, false), None);
        assert_eq!(parse_switch("ON"), Some(true));
        assert_eq!(parse_switch("0"), Some(false));
        assert_eq!(parse_switch("maybe"), None);
    }
}
