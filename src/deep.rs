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
//! - Packages that are not upgraded (git or local installs, and injected
//!   packages under `--skip-injected`) keep their requirements as constraints
//!   so upgrades cannot break them.
//! - Extras whose dependencies are already installed are included in the
//!   request (e.g. `plugin[s3]`) so their requirements are preserved.

use core::fmt::Write as _;
use core::str::FromStr;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Write as _;

use anyhow::Context;
use futures::future;
use serde::Serialize;
use tempfile::NamedTempFile;
use uv_distribution_types::{InstalledDistKind, Name};
use uv_installer::SitePackages;
use uv_pep440::Version;
use uv_pep508::VersionOrUrl;
use uv_pypi_types::VerbatimParsedUrl;
use uv_python_interpreter::PythonEnvironment;

use crate::commands::outdated::skip_reason;
use crate::config::{DeepUpgrade, normalize_name};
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

/// A requirement declared by an installed package, used to build constraints.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Dep {
    /// Normalized package name.
    pub name: String,
    /// Version specifiers such as `<2,>=1`; empty if unconstrained or a direct URL.
    pub specifier: String,
    /// Direct URL reference such as `git+https://...`; empty for a version requirement.
    pub url: String,
    /// Extras requested on this dependency, as in `plugin[s3]`.
    pub extras: Vec<String>,
}

impl Dep {
    pub fn new(
        name: &str,
        specifier: &str,
    ) -> Self {
        Self {
            name: normalize_name(name),
            specifier: specifier.to_owned(),
            ..Self::default()
        }
    }

    /// Format as a constraints-file line, or `None` if unconstrained.
    pub fn constraint(&self) -> Option<String> {
        if !self.url.is_empty() {
            Some(format!("{} @ {}", self.name, self.url))
        } else if !self.specifier.is_empty() {
            Some(format!("{}{}", self.name, self.specifier))
        } else {
            None
        }
    }
}

/// Metadata for a package installed in a venv.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Installed {
    pub version: String,
    /// True if installed from a package index (not git, local path, or editable).
    pub from_index: bool,
    /// Requirements that apply without any extra.
    pub requires: Vec<Dep>,
    /// Extra-gated requirements, keyed by extra name.
    pub extras: BTreeMap<String, Vec<Dep>>,
}

impl Installed {
    /// Infer which extras are installed by checking whether all of their
    /// required packages are present. Installed extras are not recorded in venv
    /// metadata. `own` is this package's normalized name, used to follow
    /// self-referencing extras such as `all = ["plugin[s3]", "plugin[gcs]"]`.
    pub fn installed_extras(
        &self,
        own: &str,
        installed: &InstalledPackages,
    ) -> Vec<String> {
        self.extras
            .keys()
            .filter(|extra| self.extra_installed(own, extra, installed, &BTreeSet::new()))
            .cloned()
            .collect()
    }

    fn extra_installed(
        &self,
        own: &str,
        extra: &str,
        installed: &InstalledPackages,
        seen: &BTreeSet<String>,
    ) -> bool {
        // Break cycles if an extra refers back to itself.
        if seen.contains(extra) {
            return true;
        }
        let Some(deps) = self.extras.get(extra) else {
            return false;
        };
        let mut path = seen.clone();
        path.insert(extra.to_owned());

        !deps.is_empty()
            && deps.iter().all(|dep| {
                if dep.name == own {
                    dep.extras
                        .iter()
                        .all(|nested| self.extra_installed(own, nested, installed, &path))
                } else {
                    installed.contains_key(&dep.name)
                }
            })
    }

    /// Requirements on other packages, including those from installed extras.
    pub fn active_requires(
        &self,
        own: &str,
        installed: &InstalledPackages,
    ) -> Vec<&Dep> {
        let extras = self.installed_extras(own, installed);
        self.requires
            .iter()
            .chain(
                extras
                    .iter()
                    .filter_map(|extra| self.extras.get(extra))
                    .flatten(),
            )
            .filter(|dep| dep.name != own)
            .collect()
    }
}

pub type InstalledPackages = BTreeMap<String, Installed>;

fn dep_of(requirement: &uv_pep508::Requirement<VerbatimParsedUrl>) -> Dep {
    let mut dep = Dep::new(requirement.name.as_ref(), "");
    match &requirement.version_or_url {
        Some(VersionOrUrl::VersionSpecifier(specifiers)) => dep.specifier = specifiers.to_string(),
        Some(VersionOrUrl::Url(url)) => dep.url = url.verbatim.to_string(),
        None => {},
    }
    dep.extras = requirement.extras.iter().map(ToString::to_string).collect();
    dep
}

pub fn installed_packages(env: &PythonEnvironment) -> anyhow::Result<InstalledPackages> {
    let site_packages = SitePackages::from_environment(env)?;
    let markers = env.interpreter().markers();

    let mut packages = InstalledPackages::new();
    for dist in site_packages.iter() {
        let mut package = Installed {
            version: dist.version().to_string(),
            from_index: matches!(dist.kind, InstalledDistKind::Registry(_)),
            ..Installed::default()
        };

        // Keep packages with unreadable metadata, leaving their requirements empty.
        if let Ok(metadata) = dist.read_metadata() {
            for requirement in &metadata.requires_dist {
                if requirement.marker.evaluate(markers, &[]) {
                    package.requires.push(dep_of(requirement));
                    continue;
                }
                for extra in &metadata.provides_extra {
                    if requirement
                        .marker
                        .evaluate(markers, core::slice::from_ref(extra))
                    {
                        package
                            .extras
                            .entry(extra.to_string())
                            .or_default()
                            .push(dep_of(requirement));
                    }
                }
            }
        }

        packages.insert(normalize_name(dist.name().as_ref()), package);
    }

    Ok(packages)
}

/// Normalized names of packages not required by any other installed package
/// (including installed extras).
pub fn top_level_packages(installed: &InstalledPackages) -> BTreeSet<String> {
    let required: BTreeSet<&str> = installed
        .iter()
        .flat_map(|(name, package)| package.active_requires(name, installed))
        .map(|dep| dep.name.as_str())
        .collect();

    installed
        .keys()
        .filter(|name| !required.contains(name.as_str()))
        .cloned()
        .collect()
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

/// Top-level index packages to request alongside the main and injected
/// packages, with their installed extras (e.g. `plugin[s3]`).
pub fn other_top_level(
    main_name: &str,
    injected: &[&str],
    installed: &InstalledPackages,
) -> Vec<String> {
    let main = normalize_name(main_name);
    let injected_names: BTreeSet<String> = injected.iter().map(|spec| spec_name(spec)).collect();

    top_level_packages(installed)
        .into_iter()
        .filter(|name| *name != main && !injected_names.contains(name))
        .filter_map(|name| {
            // Skip non-index installs (git, local paths) so they are not replaced by an index release.
            let package = installed.get(&name).filter(|package| package.from_index)?;
            let extras = package.installed_extras(&name, installed);
            Some(if extras.is_empty() {
                name
            } else {
                format!("{name}[{}]", extras.join(","))
            })
        })
        .collect()
}

/// Inputs for preparing a deep upgrade's requests and constraints.
#[derive(Debug, Clone, Copy)]
pub struct DeepRequest<'req> {
    pub main_name: &'req str,
    pub injected: &'req [&'req str],
    /// Whether `--skip-injected` is set, leaving injected packages untouched.
    pub skip_injected: bool,
    /// Prevent downgrading the main package. Disabled when a version is given
    /// explicitly, such as `uvenv upgrade tool==1`.
    pub main_floor: bool,
}

/// Build a constraints file to keep installed packages compatible:
/// - `name>=version` for each index-installed package (including the main
///   package only when `main_floor` is true, so explicit downgrades still
///   work). Local versions such as `2.7.0+cu128` use `==` because PEP 440
///   forbids local labels with `>=`.
/// - Requirements of top-level packages that are not upgraded (git or local
///   installs, and injected packages under `--skip-injected`), including
///   direct URL references such as `shared @ git+https://...`.
pub fn deep_constraints(
    request: DeepRequest<'_>,
    installed: &InstalledPackages,
) -> String {
    let main = normalize_name(request.main_name);
    let skipped: BTreeSet<String> = if request.skip_injected {
        request
            .injected
            .iter()
            .map(|spec| spec_name(spec))
            .collect()
    } else {
        BTreeSet::new()
    };

    let mut constraints = String::new();
    for (name, package) in installed {
        if package.from_index && (*name != main || request.main_floor) {
            let operator = if package.version.contains('+') {
                "=="
            } else {
                ">="
            };
            let _ = writeln!(constraints, "{name}{operator}{}", package.version);
        }
    }

    for name in top_level_packages(installed) {
        let Some(package) = installed.get(&name) else {
            continue;
        };
        let stays = name != main && (!package.from_index || skipped.contains(&name));
        if !stays {
            continue;
        }
        for line in package
            .active_requires(&name, installed)
            .into_iter()
            .filter_map(Dep::constraint)
        {
            let _ = writeln!(constraints, "{line}");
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
        request: DeepRequest<'_>,
    ) -> anyhow::Result<Self> {
        let before = installed_packages(env)?;

        Ok(Self {
            requests: other_top_level(request.main_name, request.injected, &before),
            constraints: temp_file_with(&deep_constraints(request, &before))?,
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

/// Dry-run deep-upgrade result for a single venv.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Resolution {
    /// Currently installed version of the main package.
    pub installed_version: String,
    /// Version of the main package after upgrading; equals `installed_version` if unchanged.
    pub available_version: String,
    /// Other packages in the venv that would be upgraded.
    pub dependencies: Vec<DepUpdate>,
}

impl Resolution {
    pub fn main_outdated(&self) -> bool {
        self.installed_version != self.available_version
    }

    pub fn has_updates(&self) -> bool {
        self.main_outdated() || !self.dependencies.is_empty()
    }
}

/// Return the main package's `(installed, available)` versions from a
/// resolution, keeping `installed` unless a newer version resolved.
pub fn main_versions(
    main_name: &str,
    installed: &InstalledPackages,
    resolved: &BTreeMap<String, String>,
) -> (String, String) {
    let main = normalize_name(main_name);
    let old = installed
        .get(&main)
        .map_or_else(String::new, |package| package.version.clone());

    let newer = resolved.get(&main).filter(|new| {
        let parsed = (Version::from_str(&old), Version::from_str(new));
        matches!(parsed, (Ok(old_version), Ok(new_version)) if new_version > old_version)
    });

    let new = newer.cloned().unwrap_or_else(|| old.clone());
    (old, new)
}

/// Run `uv pip compile` with the same requests and constraints as `uvenv upgrade`
/// to see what a deep upgrade would update.
pub async fn find_updates(
    metadata: &Metadata,
    prereleases: bool,
    ignore_constraints: bool,
    skip_injected: bool,
) -> anyhow::Result<Resolution> {
    let env = metadata
        .venv()
        .with_context(|| format!("No virtualenv for '{}'", metadata.name))?;

    let injected = metadata.vec_injected();
    let deep = DeepArgs::prepare(
        &env,
        DeepRequest {
            main_name: &metadata.name,
            injected: &injected,
            skip_injected,
            main_floor: true,
        },
    )?;

    let mut requests = vec![main_spec(metadata, ignore_constraints)];
    if !skip_injected {
        requests.extend(injected.iter().map(ToString::to_string));
    }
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
        .with_context(|| format!("Could not resolve packages for '{}'", metadata.name))?;
    let resolved = parse_resolved(&output);

    let (installed_version, available_version) =
        main_versions(&metadata.name, &deep.before, &resolved);

    Ok(Resolution {
        installed_version,
        available_version,
        dependencies: newer_versions(&metadata.name, &deep.before, &resolved),
    })
}

/// Check packages for updates.
///
/// Packages using deep upgrade are resolved with `uv pip compile` and returned
/// in the map by name. Other packages check the package index directly and
/// record the result in `metadata.outdated`.
pub async fn check_packages(
    items: &mut [Metadata],
    deep: &DeepUpgrade,
    prereleases: bool,
    ignore_constraints: bool,
    skip_injected: bool,
) -> HashMap<String, anyhow::Result<Resolution>> {
    let checks = items.iter_mut().map(|metadata| async move {
        if deep.applies_to(&metadata.name)
            && skip_reason(&metadata.install_spec, metadata.editable).is_none()
        {
            let resolution =
                find_updates(metadata, prereleases, ignore_constraints, skip_injected).await;
            Some((metadata.name.clone(), resolution))
        } else {
            metadata
                .check_for_update(prereleases, ignore_constraints)
                .await;
            None
        }
    });

    future::join_all(checks)
        .await
        .into_iter()
        .flatten()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn package(
        version: &str,
        from_index: bool,
        requires: &[(&str, &str)],
    ) -> Installed {
        Installed {
            version: version.to_owned(),
            from_index,
            requires: requires
                .iter()
                .map(|(name, specifier)| Dep::new(name, specifier))
                .collect(),
            extras: BTreeMap::new(),
        }
    }

    const fn request<'req>(
        main_name: &'req str,
        injected: &'req [&'req str],
        skip_injected: bool,
        main_floor: bool,
    ) -> DeepRequest<'req> {
        DeepRequest {
            main_name,
            injected,
            skip_injected,
            main_floor,
        }
    }

    fn installed(items: &[(&str, Installed)]) -> InstalledPackages {
        items
            .iter()
            .map(|(name, package)| ((*name).to_owned(), package.clone()))
            .collect()
    }

    fn simple(items: &[(&str, &str, bool)]) -> InstalledPackages {
        items
            .iter()
            .map(|(name, version, from_index)| {
                ((*name).to_owned(), package(version, *from_index, &[]))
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
            ("edwh", package("1.0", true, &[("b2", ">=4")])),
            ("b2", package("4.8.0", true, &[])),
            ("plotext", package("5.0", true, &[])),
            ("edwh-b2-plugin", package("0.2.7", true, &[("b2", "<5")])),
            ("local-tool", package("0.1", false, &[])),
        ]);

        assert_eq!(
            top_level_packages(&packages),
            BTreeSet::from(["edwh", "edwh-b2-plugin", "local-tool", "plotext"].map(String::from))
        );
        assert_eq!(
            other_top_level("edwh", &["Plotext>=5"], &packages),
            ["edwh-b2-plugin"]
        );
    }

    #[test]
    fn installed_extras_are_requested_and_their_dependencies_are_not_top_level() {
        let mut plugin = package("1.0", true, &[]);
        plugin
            .extras
            .insert("s3".into(), vec![Dep::new("shared", "<2")]);
        plugin
            .extras
            .insert("gcs".into(), vec![Dep::new("gcs-lib", "")]);
        let packages = installed(&[("plugin", plugin), ("shared", package("1.5", true, &[]))]);

        assert_eq!(
            top_level_packages(&packages),
            BTreeSet::from(["plugin".to_owned()])
        );
        assert_eq!(other_top_level("edwh", &[], &packages), ["plugin[s3]"]);
    }

    #[test]
    fn constraints_prevent_downgrades_except_for_the_main_package() {
        let packages = simple(&[
            ("b2", "4.8.0", true),
            ("edwh", "1.0", true),
            ("local-tool", "0.1", false),
            ("torch", "2.7.0+cu128", true),
        ]);
        assert_eq!(
            deep_constraints(request("edwh", &[], false, false), &packages),
            "b2>=4.8.0\ntorch==2.7.0+cu128\n"
        );
        assert_eq!(
            deep_constraints(request("edwh", &[], false, true), &packages),
            "b2>=4.8.0\nedwh>=1.0\ntorch==2.7.0+cu128\n"
        );
    }

    #[test]
    fn packages_that_stay_keep_their_requirements() {
        let packages = installed(&[
            ("edwh", package("1.0", true, &[])),
            ("git-plugin", package("0.1", false, &[("shared", "<2")])),
            ("injected", package("3.0", true, &[("other", "<3,>=1")])),
            ("shared", package("1.5", true, &[])),
            ("other", package("1.0", true, &[])),
        ]);

        let constraints = deep_constraints(request("edwh", &["injected"], false, true), &packages);
        assert!(constraints.contains("shared<2\n"));
        assert!(!constraints.contains("other<3"));

        let skipped = deep_constraints(request("edwh", &["injected"], true, true), &packages);
        assert!(skipped.contains("other<3,>=1\n"));
    }

    #[test]
    fn direct_references_of_packages_that_stay_are_kept() {
        let mut git_plugin = package("0.1", false, &[]);
        git_plugin.requires.push(Dep {
            url: "git+https://example.com/shared@abc".into(),
            ..Dep::new("shared", "")
        });
        let packages = installed(&[
            ("git-plugin", git_plugin),
            ("shared", package("1.5", false, &[])),
        ]);
        assert!(
            deep_constraints(request("edwh", &[], false, true), &packages)
                .contains("shared @ git+https://example.com/shared@abc\n")
        );
    }

    #[test]
    fn extras_that_refer_to_the_package_itself() {
        let mut plugin = package("1.0", true, &[]);
        plugin.extras.insert(
            "all".into(),
            vec![Dep {
                extras: vec!["s3".into()],
                ..Dep::new("plugin", "")
            }],
        );
        plugin
            .extras
            .insert("s3".into(), vec![Dep::new("boto", "<2")]);

        // Without boto, neither s3 nor all is installed, and plugin stays top-level.
        let without = installed(&[("plugin", plugin.clone())]);
        assert_eq!(
            top_level_packages(&without),
            BTreeSet::from(["plugin".to_owned()])
        );
        assert_eq!(other_top_level("edwh", &[], &without), ["plugin"]);

        let with = installed(&[("plugin", plugin), ("boto", package("1.5", true, &[]))]);
        assert_eq!(
            top_level_packages(&with),
            BTreeSet::from(["plugin".to_owned()])
        );
        assert_eq!(other_top_level("edwh", &[], &with), ["plugin[all,s3]"]);
    }

    #[test]
    fn resolved_versions_are_compared_with_installed_ones() {
        let compiled = "edwh==1.1\nb2==4.8.0\nedwh-b2-plugin==0.2.8\n  # via something\nnew-dep==1.0 ; python_version >= '3.10'\ntool @ git+https://example.com/tool\n";
        let resolved = parse_resolved(compiled);
        assert_eq!(resolved.get("new-dep").map(String::as_str), Some("1.0"));
        assert!(!resolved.contains_key("tool"));

        let packages = simple(&[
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
        assert_eq!(
            main_versions("edwh", &packages, &resolved),
            ("1.0".to_owned(), "1.1".to_owned())
        );
        // Even if a newer version exists on the index, resolving to 1.0 means no update.
        let kept = parse_resolved("edwh==1.0\n");
        assert_eq!(
            main_versions("edwh", &packages, &kept),
            ("1.0".to_owned(), "1.0".to_owned())
        );
    }

    #[test]
    fn changes_leave_out_the_main_package() {
        let before = simple(&[("edwh", "1.0", true), ("b2", "4.8.0", true)]);
        let after = simple(&[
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
