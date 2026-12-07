//! Deep upgrades: upgrade other packages in a venv (such as tool-installed
//! plugins) alongside the main and injected packages.
//!
//! To avoid breaking the environment:
//! - Only top-level packages (nothing else in the venv depends on them) are
//!   requested by name; their dependencies upgrade via `--upgrade`. Requesting
//!   every installed package by name can let the resolver downgrade one package
//!   to upgrade another.
//! - Every index-installed package gets a `name>=installed` constraint so
//!   nothing is downgraded.

use core::fmt::Write as _;
use core::str::FromStr;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;

use anyhow::Context;
use serde::Serialize;
use tempfile::NamedTempFile;
use uv_distribution_types::{InstalledDistKind, Name};
use uv_installer::SitePackages;
use uv_pep440::Version;
use uv_python_interpreter::PythonEnvironment;

use crate::config::normalize_name;
use crate::metadata::Metadata;
use crate::uv::uv_get_output;

/// Version change for a non-main package in a venv.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct DepUpdate {
    pub name: String,
    /// Empty if the package is newly installed.
    pub installed_version: String,
    pub available_version: String,
}

impl DepUpdate {
    pub fn describe(&self) -> String {
        if self.installed_version.is_empty() {
            format!("{} {} (new)", self.name, self.available_version)
        } else {
            format!(
                "{} {} -> {}",
                self.name, self.installed_version, self.available_version
            )
        }
    }
}

/// Metadata for a package installed in a venv.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    pub version: String,
    /// True if installed from a package index (not git, local path, or editable).
    pub from_index: bool,
}

pub type InstalledPackages = BTreeMap<String, Installed>;

pub fn installed_packages(env: &PythonEnvironment) -> anyhow::Result<InstalledPackages> {
    let site_packages = SitePackages::from_environment(env)?;

    Ok(site_packages
        .iter()
        .map(|dist| {
            (
                normalize_name(dist.name().as_ref()),
                Installed {
                    version: dist.version().to_string(),
                    from_index: matches!(dist.kind, InstalledDistKind::Registry(_)),
                },
            )
        })
        .collect())
}

/// Return normalized names of packages not required by any other installed package.
///
/// Extra-gated requirements are ignored because installed extras are not recorded;
/// at worst this treats an extra dependency as top-level and requests it by name.
pub fn top_level_packages(env: &PythonEnvironment) -> anyhow::Result<BTreeSet<String>> {
    let site_packages = SitePackages::from_environment(env)?;
    let markers = env.interpreter().markers();

    let mut required = BTreeSet::new();
    for dist in site_packages.iter() {
        // Packages with unreadable metadata fall through as top-level.
        let Ok(metadata) = dist.read_metadata() else {
            continue;
        };

        for requirement in &metadata.requires_dist {
            if requirement.marker.evaluate(markers, &[]) {
                required.insert(normalize_name(requirement.name.as_ref()));
            }
        }
    }

    Ok(site_packages
        .iter()
        .map(|dist| normalize_name(dist.name().as_ref()))
        .filter(|name| !required.contains(name))
        .collect())
}

/// Extract the normalized package name from a requirement spec (e.g. `foo[bar]>=1` -> `foo`).
pub fn spec_name(spec: &str) -> String {
    let name: String = spec
        .trim()
        .chars()
        .take_while(|char| char.is_ascii_alphanumeric() || matches!(char, '-' | '_' | '.'))
        .collect();
    normalize_name(&name)
}

/// Top-level index packages to request alongside the main and injected packages.
pub fn other_top_level(
    main_name: &str,
    injected: &[&str],
    installed: &InstalledPackages,
    top_level: &BTreeSet<String>,
) -> Vec<String> {
    let main = normalize_name(main_name);
    let injected_names: BTreeSet<String> = injected.iter().map(|spec| spec_name(spec)).collect();

    top_level
        .iter()
        .filter(|name| **name != main && !injected_names.contains(*name))
        // Skip non-index installs (git, local paths) so they are not replaced by an index release.
        .filter(|name| installed.get(*name).is_some_and(|package| package.from_index))
        .cloned()
        .collect()
}

/// Build `name>=version` constraints for all index packages except the main package,
/// which keeps its own version spec (allowing explicit downgrades).
pub fn no_downgrade_constraints(
    main_name: &str,
    installed: &InstalledPackages,
) -> String {
    let main = normalize_name(main_name);

    let mut constraints = String::new();
    for (name, package) in installed {
        if package.from_index && *name != main {
            let _ = writeln!(constraints, "{name}>={}", package.version);
        }
    }
    constraints
}

pub fn temp_file_with(contents: &str) -> anyhow::Result<NamedTempFile> {
    let mut file = tempfile::Builder::new()
        .prefix("uvenv-")
        .suffix(".txt")
        .tempfile()?;
    file.write_all(contents.as_bytes())?;
    file.flush()?;
    Ok(file)
}

/// Extra arguments and pre-upgrade state for a deep `uv pip install --upgrade`.
pub struct DeepArgs {
    pub requests: Vec<String>,
    pub constraints: NamedTempFile,
    pub before: InstalledPackages,
}

impl DeepArgs {
    pub fn prepare(
        env: &PythonEnvironment,
        main_name: &str,
        injected: &[&str],
    ) -> anyhow::Result<Self> {
        let before = installed_packages(env)?;
        let top_level = top_level_packages(env)?;

        Ok(Self {
            requests: other_top_level(main_name, injected, &before, &top_level),
            constraints: temp_file_with(&no_downgrade_constraints(main_name, &before))?,
            before,
        })
    }

    pub fn constraints_path(&self) -> String {
        self.constraints.path().to_string_lossy().into_owned()
    }
}

/// Diff installed packages before and after an upgrade, excluding the main package.
pub fn changes(
    main_name: &str,
    before: &InstalledPackages,
    after: &InstalledPackages,
) -> Vec<DepUpdate> {
    let main = normalize_name(main_name);

    after
        .iter()
        .filter(|(name, _)| **name != main)
        .filter_map(|(name, package)| {
            let old = before.get(name).map(|old| old.version.clone());
            (old.as_deref() != Some(package.version.as_str())).then(|| DepUpdate {
                name: name.clone(),
                installed_version: old.unwrap_or_default(),
                available_version: package.version.clone(),
            })
        })
        .collect()
}

/// Parse `name==version` lines from `uv pip compile` output into a normalized map.
pub fn parse_resolved(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .map(|line| line.split('#').next().unwrap_or_default().trim())
        .filter_map(|line| {
            let (name, rest) = line.split_once("==")?;
            let version = rest.split(';').next().unwrap_or_default().trim();
            (!version.is_empty()).then(|| (spec_name(name), version.to_owned()))
        })
        .collect()
}

/// Index packages (excluding the main package) whose resolved version is newer than installed.
pub fn newer_versions(
    main_name: &str,
    installed: &InstalledPackages,
    resolved: &BTreeMap<String, String>,
) -> Vec<DepUpdate> {
    let main = normalize_name(main_name);

    resolved
        .iter()
        .filter(|(name, _)| **name != main)
        .filter_map(|(name, new)| {
            let package = installed.get(name).filter(|package| package.from_index)?;
            let old_version = Version::from_str(&package.version).ok()?;
            let new_version = Version::from_str(new).ok()?;

            (new_version > old_version).then(|| DepUpdate {
                name: name.clone(),
                installed_version: package.version.clone(),
                available_version: new.clone(),
            })
        })
        .collect()
}

/// Build the main package's requirement spec, preserving extras and optional version constraint.
pub fn main_spec(
    metadata: &Metadata,
    ignore_constraints: bool,
) -> String {
    let mut spec = metadata.name.clone();
    if !metadata.extras.is_empty() {
        let extras: BTreeSet<&String> = metadata.extras.iter().collect();
        spec.push('[');
        spec.push_str(&extras.into_iter().cloned().collect::<Vec<_>>().join(","));
        spec.push(']');
    }
    if !ignore_constraints {
        spec.push_str(&metadata.requested_version);
    }
    spec
}

/// Dry-run resolution with `uv pip compile` to find non-main packages a deep upgrade would update.
pub async fn find_updates(
    metadata: &Metadata,
    prereleases: bool,
    ignore_constraints: bool,
) -> anyhow::Result<Vec<DepUpdate>> {
    let env = metadata
        .venv()
        .with_context(|| format!("No virtualenv for '{}'", metadata.name))?;

    let injected = metadata.vec_injected();
    let deep = DeepArgs::prepare(&env, &metadata.name, &injected)?;

    let mut requests = vec![main_spec(metadata, ignore_constraints)];
    requests.extend(injected.iter().map(ToString::to_string));
    requests.extend(deep.requests.iter().cloned());
    let mut requirements_text = requests.join("\n");
    requirements_text.push('\n');
    let requirements = temp_file_with(&requirements_text)?;

    let requirements_path = requirements.path().to_string_lossy().into_owned();
    let constraints_path = deep.constraints_path();
    let python = env.python_executable().to_string_lossy().into_owned();

    let mut args = vec![
        "pip",
        "compile",
        &requirements_path,
        "--constraint",
        &constraints_path,
        "--python",
        &python,
        "--no-header",
        "--no-annotate",
        "--quiet",
    ];
    if prereleases {
        args.extend(["--prerelease", "allow"]);
    }

    let output = uv_get_output(&args)
        .await
        .with_context(|| format!("Could not resolve the packages of '{}'", metadata.name))?;

    Ok(newer_versions(
        &metadata.name,
        &deep.before,
        &parse_resolved(&output),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn installed(items: &[(&str, &str, bool)]) -> InstalledPackages {
        items
            .iter()
            .map(|(name, version, from_index)| {
                (
                    (*name).to_owned(),
                    Installed {
                        version: (*version).to_owned(),
                        from_index: *from_index,
                    },
                )
            })
            .collect()
    }

    #[test]
    fn spec_names_are_normalized() {
        assert_eq!(spec_name("Edwh_B2-Plugin[all]>=1"), "edwh-b2-plugin");
        assert_eq!(spec_name("plotext"), "plotext");
        assert_eq!(spec_name("tool @ git+https://example.com/tool"), "tool");
    }

    #[test]
    fn only_other_index_top_level_packages_are_requested() {
        let packages = installed(&[
            ("edwh", "1.0", true),
            ("plotext", "5.0", true),
            ("edwh-b2-plugin", "0.2.7", true),
            ("local-tool", "0.1", false),
        ]);
        let top_level: BTreeSet<String> = ["edwh", "plotext", "edwh-b2-plugin", "local-tool"]
            .map(String::from)
            .into();

        assert_eq!(
            other_top_level("edwh", &["Plotext>=5"], &packages, &top_level),
            ["edwh-b2-plugin"]
        );
    }

    #[test]
    fn constraints_prevent_downgrades_except_for_the_main_package() {
        let packages = installed(&[
            ("b2", "4.8.0", true),
            ("edwh", "1.0", true),
            ("local-tool", "0.1", false),
        ]);
        assert_eq!(no_downgrade_constraints("edwh", &packages), "b2>=4.8.0\n");
    }

    #[test]
    fn resolved_versions_are_compared_with_installed_ones() {
        let compiled = "edwh==1.1\nb2==4.8.0\nedwh-b2-plugin==0.2.8\n  # via something\nnew-dep==1.0 ; python_version >= '3.10'\ntool @ git+https://example.com/tool\n";
        let resolved = parse_resolved(compiled);
        assert_eq!(resolved.get("new-dep").map(String::as_str), Some("1.0"));
        assert!(!resolved.contains_key("tool"));

        let packages = installed(&[
            ("edwh", "1.0", true),
            ("b2", "4.8.0", true),
            ("edwh-b2-plugin", "0.2.7", true),
        ]);
        assert_eq!(
            newer_versions("edwh", &packages, &resolved),
            [DepUpdate {
                name: "edwh-b2-plugin".into(),
                installed_version: "0.2.7".into(),
                available_version: "0.2.8".into(),
            }]
        );
    }

    #[test]
    fn changes_leave_out_the_main_package() {
        let before = installed(&[("edwh", "1.0", true), ("b2", "4.8.0", true)]);
        let after = installed(&[
            ("edwh", "1.1", true),
            ("b2", "4.9.0", true),
            ("new-dep", "1.0", true),
        ]);
        let found: Vec<String> = changes("edwh", &before, &after)
            .iter()
            .map(DepUpdate::describe)
            .collect();
        assert_eq!(found, ["b2 4.8.0 -> 4.9.0", "new-dep 1.0 (new)"]);
    }
}
