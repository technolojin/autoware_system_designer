// Copyright 2026 TIER IV, inc.
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! The package at the repository root, which `cargo install --path .` builds `awsd` from for the pre-commit
//! hook, against this workspace: same package values, same sources, same dependencies and the crate versions
//! of this workspace's `Cargo.lock`, both as exact requirements in the manifest and in the root `Cargo.lock`.
//!
//! To bring the root back in line: copy the versions of `rust/Cargo.lock` into the `cfg(any())` table of the
//! root `Cargo.toml`, then run `cargo generate-lockfile` at the repository root.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// The crates of this workspace, as a path from the repository root.
const WORKSPACE: &str = "autoware_system_designer/rust";

/// The table of the root manifest that holds one exact requirement for every crate of the registry.
const PINS: &str = "target.'cfg(any())'.dependencies";

fn workspace_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

/// The repository root, or `None` where the ROS package was released without it.
fn repository_root() -> Option<PathBuf> {
    let root = workspace_dir().join("../..");
    root.join("Cargo.toml").is_file().then_some(root)
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// The tables of a manifest whose values each stand on one line: header and `key = value` pairs in file order.
/// A dotted key keeps its first part, so `indexmap.workspace = true` is the key `indexmap`.
fn tables(text: &str) -> Vec<(String, Vec<(String, String)>)> {
    let mut tables = vec![(String::new(), Vec::new())];
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            let header = line.trim_matches(|c| c == '[' || c == ']').to_string();
            tables.push((header, Vec::new()));
        } else if let Some((key, value)) = line.split_once('=') {
            let key = key.trim().split('.').next().unwrap_or_default().to_string();
            if let Some((_, entries)) = tables.last_mut() {
                entries.push((key, value.trim().to_string()));
            }
        }
    }
    tables
}

/// The entries of the one table of a manifest with this header.
fn table(text: &str, header: &str) -> BTreeMap<String, String> {
    let mut found = tables(text).into_iter().filter(|(name, _)| name == header);
    let entries = found.next().unwrap_or_else(|| panic!("no table [{header}]")).1;
    assert!(found.next().is_none(), "more than one table [{header}]");
    entries.into_iter().collect()
}

fn unquoted(value: &str) -> String {
    value.trim_matches('"').to_string()
}

/// Names of the crates a manifest depends on outside its tests.
fn dependency_names(manifest: &str) -> BTreeSet<String> {
    tables(manifest)
        .into_iter()
        .filter(|(header, _)| header.ends_with("dependencies") && !header.ends_with("dev-dependencies"))
        .flat_map(|(_, entries)| entries.into_iter().map(|(name, _)| name))
        .collect()
}

/// A package of a lock file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Locked {
    version: String,
    /// Source and checksum lines; empty for a crate of a path.
    origin: Vec<String>,
    dependencies: BTreeSet<String>,
}

/// Lock file format version and the packages by name. No crate is locked in two versions.
fn lock(path: &Path) -> (String, BTreeMap<String, Locked>) {
    let text = read(path);
    let mut blocks = text.split("[[package]]\n");
    let head = blocks.next().unwrap_or_default();
    let format = head
        .lines()
        .find(|line| line.starts_with("version = "))
        .unwrap_or_default()
        .to_string();
    let mut packages = BTreeMap::new();
    for block in blocks {
        let (mut name, mut version, mut origin) = (String::new(), String::new(), Vec::new());
        let mut dependencies = BTreeSet::new();
        for line in block.lines() {
            if let Some(value) = line.strip_prefix("name = ") {
                name = unquoted(value);
            } else if let Some(value) = line.strip_prefix("version = ") {
                version = unquoted(value);
            } else if line.starts_with("source = ") || line.starts_with("checksum = ") {
                origin.push(line.to_string());
            } else if line.starts_with(" \"") {
                dependencies.insert(unquoted(line.trim().trim_end_matches(',')));
            }
        }
        let package = Locked {
            version,
            origin,
            dependencies,
        };
        assert!(
            packages.insert(name.clone(), package).is_none(),
            "{}: {name} is locked in two versions; the root manifest then needs one renamed requirement each",
            path.display()
        );
    }
    (format, packages)
}

#[test]
fn root_manifest_builds_the_binary_of_this_crate() {
    let Some(root) = repository_root() else { return };
    let manifest = read(&root.join("Cargo.toml"));
    let workspace = read(&workspace_dir().join("Cargo.toml"));
    let cli = read(&workspace_dir().join("awsd-cli/Cargo.toml"));

    let (package, shared) = (table(&manifest, "package"), table(&workspace, "workspace.package"));
    for key in ["version", "edition", "rust-version", "license"] {
        assert_eq!(
            package.get(key),
            shared.get(key),
            "[package] {key} of the root manifest"
        );
    }

    let (binary, cli_binary) = (table(&manifest, "bin"), table(&cli, "bin"));
    assert_eq!(binary.get("name"), cli_binary.get("name"));
    let source = format!("{WORKSPACE}/awsd-cli/{}", unquoted(&cli_binary["path"]));
    assert_eq!(unquoted(&binary["path"]), source);
    assert!(root.join(&source).is_file(), "{source}");

    // Same crates as awsd-cli, each as the workspace states it.
    let dependencies = table(&manifest, "dependencies");
    let names: BTreeSet<String> = dependencies.keys().cloned().collect();
    assert_eq!(
        names,
        dependency_names(&cli),
        "[dependencies] of the root manifest and of awsd-cli"
    );
    for (name, requirement) in &table(&workspace, "workspace.dependencies") {
        let Some(stated) = dependencies.get(name) else { continue };
        let expected = requirement.replace("path = \"", &format!("path = \"{WORKSPACE}/"));
        assert_eq!(stated, &expected, "requirement on {name} in the root manifest");
    }

    let excluded = table(&manifest, "workspace");
    assert_eq!(excluded.get("exclude"), Some(&format!("[\"{WORKSPACE}\"]")));
}

#[test]
fn root_manifest_and_lock_hold_the_versions_of_this_workspace() {
    let Some(root) = repository_root() else { return };
    let manifest = read(&root.join("Cargo.toml"));
    let (root_format, root_lock) = lock(&root.join("Cargo.lock"));
    let (format, workspace_lock) = lock(&workspace_dir().join("Cargo.lock"));
    assert_eq!(root_format, format, "lock file format");

    // Every crate of the registry is the package this workspace locks, and has its exact requirement.
    let pins = table(&manifest, PINS);
    let registry = root_lock.iter().filter(|(_, package)| !package.origin.is_empty());
    for (name, package) in registry.clone() {
        assert_eq!(Some(package), workspace_lock.get(name), "{name} in the root Cargo.lock");
        let pin = format!("{{ version = \"={}\", default-features = false }}", package.version);
        assert_eq!(
            pins.get(name),
            Some(&pin),
            "requirement on {name} in [{PINS}] of the root manifest"
        );
    }
    let unlocked: Vec<&String> = pins.keys().filter(|name| !root_lock.contains_key(*name)).collect();
    assert!(
        unlocked.is_empty(),
        "[{PINS}] of the root manifest names {unlocked:?}, the root Cargo.lock does not"
    );
    assert_eq!(registry.count(), pins.len());

    // Every crate of a path is locked with the dependencies its manifest states, so none is missing above.
    let root_package = unquoted(&table(&manifest, "package")["name"]);
    for (name, package) in root_lock.iter().filter(|(_, package)| package.origin.is_empty()) {
        let stated = if *name == root_package {
            dependency_names(&manifest)
        } else {
            assert_eq!(
                Some(&package.version),
                workspace_lock.get(name).map(|locked| &locked.version)
            );
            dependency_names(&read(&workspace_dir().join(name).join("Cargo.toml")))
        };
        assert_eq!(
            package.dependencies, stated,
            "dependencies of {name} in the root Cargo.lock"
        );
    }
    for name in root_lock.values().flat_map(|package| &package.dependencies) {
        assert!(root_lock.contains_key(name), "{name} is missing in the root Cargo.lock");
    }
}
