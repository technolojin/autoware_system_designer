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

//! Packages each compute unit of a mode needs, from the exported system structure.
//!
//! `run` packages hold what the launch of a unit executes: node executables, component plugins and launch files.
//! `data` packages hold files its launch reads: parameter files and resources named by package. `design`
//! packages hold the design files the mode is built from, over every unit, base designs of variants included. A
//! deploy names the packages its argument values point into, and the packages a launch names through its
//! arguments, such as `$(find-pkg-share $(var model)_description)`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use indexmap::IndexMap;
use regex::Regex;

use awsd_base::common::substitutions::var_pattern;
use awsd_base::{vmap, Logger, Map, Value};
use awsd_export::structure::json_io::launched_nodes;

use super::subsystem_parameters::PackagePaths;

static LOGGER: Logger = Logger::new("autoware_system_designer.generator.unit_packages");

const DESIGN_FILE_KEYS: [&str; 2] = ["source_file", "file_path"];
const PACKAGE_NAME: &str = "[A-Za-z][A-Za-z0-9_]*";
/// White space as Python's `\s` reads it, and the same inside a negated class.
const NO_SPACE: &str = r"\s\x1c-\x1f";
const SPACE: &str = r"[\s\x1c-\x1f]";

/// A package named by substitution or by resource URL; the URL form still has to end at a `/` or at the end.
fn package_reference() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(&format!(
            r"\$\(find-pkg-(?:share|prefix){SPACE}+({PACKAGE_NAME}){SPACE}*\)|package://({PACKAGE_NAME})"
        ))
        .expect("pattern")
    })
}

/// A package reference whose name holds a launch argument.
fn argument_package_reference() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        let substitution = format!(r"\$\(find-pkg-(?:share|prefix){SPACE}+[^(){NO_SPACE}]*\$\(var{SPACE}");
        let url = format!(r"package://[^/{NO_SPACE}]*\$\(var{SPACE}");
        Regex::new(&format!("{substitution}|{url}")).expect("pattern")
    })
}

fn strings<'a>(value: &'a Value, found: &mut Vec<&'a str>) {
    match value {
        Value::Str(text) => found.push(text),
        Value::Map(map) => map.values().for_each(|item| strings(item, found)),
        Value::List(items) => items.iter().for_each(|item| strings(item, found)),
        _ => {}
    }
}

/// Packages a text names.
fn text_packages(text: &str, packages: &mut BTreeSet<String>) {
    for found in package_reference().captures_iter(text) {
        if let Some(name) = found.get(1) {
            packages.insert(name.as_str().to_string());
        } else if let Some(name) = found.get(2) {
            let rest = &text[name.end()..];
            if rest.is_empty() || rest.starts_with('/') || rest == "\n" {
                packages.insert(name.as_str().to_string());
            }
        }
    }
}

/// Packages the strings of a value name, by substitution, resource URL or a path under a package directory.
pub fn referenced_packages(value: &Value, package_paths: &PackagePaths) -> BTreeSet<String> {
    let portable = package_paths.portable(value);
    let mut texts = Vec::new();
    strings(&portable, &mut texts);
    let mut packages = BTreeSet::new();
    for text in texts {
        text_packages(text, &mut packages);
    }
    packages
}

fn truthy(data: &Value, key: &str) -> bool {
    data.get(key).is_some_and(Value::truthy)
}

/// The launcher of a node; an empty mapping without one.
fn launcher(node: &Value) -> Value {
    node.get("launcher")
        .filter(|launcher| launcher.truthy())
        .cloned()
        .unwrap_or_else(|| Value::Map(Map::new()))
}

/// Strings of the launchers of the launched nodes of each payload.
fn launcher_strings(payloads: &[&Value]) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for data in payloads {
        for node in launched_nodes(data) {
            if truthy(node, "compute_unit") && !truthy(node, "design_only") {
                let launcher = launcher(node);
                let mut texts = Vec::new();
                strings(&launcher, &mut texts);
                found.extend(texts.into_iter().map(str::to_string));
            }
        }
    }
    found
}

/// Packages a deploy reads: the ones its argument values point into, and the ones a launch names through an
/// argument the deploy sets.
///
/// The launcher strings are gone through in sorted order, which is the order of the warnings.
pub fn deploy_packages(arguments: &Value, payloads: &[&Value], package_paths: &PackagePaths) -> BTreeSet<String> {
    let mut packages = referenced_packages(arguments, package_paths);
    let mut values: IndexMap<String, String> = IndexMap::new();
    for argument in arguments.items() {
        if let (Some(name), Some(value)) = (argument.get_some("name"), argument.get_some("value")) {
            if argument.is_map() {
                values.insert(name.py_str(), value.py_str());
            }
        }
    }
    for text in launcher_strings(payloads) {
        if !argument_package_reference().is_match(&text) {
            continue;
        }
        let substituted = var_pattern()
            .replace_all(&text, |found: &regex::Captures| {
                let name = found.get(1).map_or("", |name| name.as_str());
                values.get(name).cloned().unwrap_or_else(|| found[0].to_string())
            })
            .into_owned();
        if argument_package_reference().is_match(&substituted) {
            LOGGER.warning(format!(
                "Package of '{text}' is not listed: the deploy sets no value for its launch argument"
            ));
        }
        let before = referenced_packages(&Value::from(text.as_str()), package_paths);
        let after = referenced_packages(&Value::from(substituted), package_paths);
        packages.extend(after.difference(&before).cloned());
    }
    packages
}

fn run_packages(node: &Value) -> BTreeSet<String> {
    let launcher = launcher(node);
    let own = launcher
        .get("package")
        .filter(|package| package.truthy())
        .or_else(|| node.get("package"));
    let components = launcher.get("container_components").map_or(&[][..], Value::items);
    own.into_iter()
        .chain(components.iter().filter_map(|component| component.get("package")))
        .filter(|package| package.truthy())
        .map(Value::py_str)
        .collect()
}

fn names(packages: impl IntoIterator<Item = String>) -> Value {
    Value::List(packages.into_iter().map(Value::Str).collect())
}

/// Run and data packages of each compute unit that launches a node, by unit name in sorted order.
pub fn unit_packages(data: &Value, package_paths: &PackagePaths) -> Map {
    let mut run: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut referenced: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for node in launched_nodes(data) {
        let Some(unit) = node.get("compute_unit").filter(|unit| unit.truthy()) else {
            continue;
        };
        if truthy(node, "design_only") {
            continue;
        }
        let unit = unit.py_str();
        run.entry(unit.clone()).or_default().extend(run_packages(node));
        let parameter_files = node.get("parameter_files").map_or(&[][..], Value::items);
        let paths: Vec<Value> = parameter_files
            .iter()
            .map(|file| file.get("path").cloned().unwrap_or(Value::Null))
            .collect();
        let read = Value::List(vec![launcher(node), Value::List(paths)]);
        referenced
            .entry(unit)
            .or_default()
            .extend(referenced_packages(&read, package_paths));
    }
    let mut units = Map::new();
    for (unit, packages) in run {
        let data: Vec<String> = referenced
            .get(&unit)
            .map(|read| read.difference(&packages).cloned().collect())
            .unwrap_or_default();
        units.insert(unit, vmap! {"run" => names(packages), "data" => names(data)});
    }
    units
}

fn design_files<'a>(value: &'a Value, found: &mut BTreeSet<&'a str>) {
    match value {
        Value::Map(map) => {
            for (key, item) in map {
                match (key.as_str(), item) {
                    (Some(key), Value::Str(path)) if DESIGN_FILE_KEYS.contains(&key) => {
                        found.insert(path);
                    }
                    _ => design_files(item, found),
                }
            }
        }
        Value::List(items) => items.iter().for_each(|item| design_files(item, found)),
        _ => {}
    }
}

/// Packages owning the design files the given structure payloads were built from, and the files the build of
/// the mode read.
pub fn design_packages<S: AsRef<str>>(
    payloads: &[&Value],
    file_package_map: &IndexMap<String, String>,
    read_files: &[S],
    package_paths: &PackagePaths,
) -> Vec<String> {
    let mut files = BTreeSet::new();
    for payload in payloads {
        design_files(payload, &mut files);
    }
    files.extend(read_files.iter().map(AsRef::as_ref));
    let mut packages: BTreeSet<String> = files
        .iter()
        .filter_map(|path| file_package_map.get(*path).cloned())
        .collect();
    let unmapped: Vec<Value> = files
        .iter()
        .filter(|path| !file_package_map.contains_key(**path))
        .map(|path| Value::from(*path))
        .collect();
    packages.extend(referenced_packages(&Value::List(unmapped), package_paths));
    packages.into_iter().collect()
}
