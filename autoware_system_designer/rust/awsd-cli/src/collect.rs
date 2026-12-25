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

//! `awsd collect`: the design manifests of a workspace.
//!
//! One manifest per package lists its design files, and `_package_map.yaml` maps every package of the
//! workspace to its share directory and its source directory. A deployment build reads them, so it sees the
//! design files of the whole workspace without depending on the build order of the packages.

use std::collections::HashSet;
use std::path::Path;
use std::process::ExitCode;

use awsd_base::log::print_out;
use awsd_base::yaml::{self, DumpOptions, Flavor};
use awsd_base::{ospath, paths, vmap, Map, Value};
use indexmap::IndexMap;

use crate::args::{Args, Spec, Stop};

const IGNORE_MARKERS: [&str; 2] = ["COLCON_IGNORE", "AMENT_IGNORE"];
const AMENT_PACKAGES_INDEX: &str = "share/ament_index/resource_index/packages";

pub fn spec() -> Spec {
    Spec {
        command: "collect",
        about: "Collect the design manifests of the workspace a package is built in.",
        positionals: vec![
            (
                "start_path",
                "Path to start searching for the workspace root (usually the package directory)",
                true,
            ),
            ("output_dir", "Directory to save manifests", true),
            ("install_prefix", "CMAKE_INSTALL_PREFIX", true),
        ],
        rest: None,
        options: vec![
            (
                "--package-map-mode",
                "How package_map paths are written: 'install' uses install_prefix/share/<pkg>, 'source' the \
                 source package directories (no build needed)",
                Some("install"),
            ),
            (
                "--anchor",
                "Base directory that manifest paths are written relative to, recorded as 'workspace_root'; \
                 absolute paths are written when omitted",
                None,
            ),
            (
                "--workspace-root",
                "Colcon workspace root; the scan covers the deploying package, the top-level workspace \
                 directory holding it, and <workspace-root>/src",
                None,
            ),
            (
                "--log-file",
                "File the output is also written to; the terminal then shows errors alone",
                None,
            ),
        ],
        flags: vec![(
            "--include-installed",
            "Also map installed packages outside the scan roots (workspace install, then AMENT_PREFIX_PATH)",
        )],
    }
}

/// A path is ignored when any directory between `root_dir` and it holds an ignore marker.
fn is_ignored_path(path: &str, root_dir: &str) -> bool {
    let start = if ospath::is_file(path) {
        ospath::dirname(path).to_string()
    } else {
        path.to_string()
    };
    let mut current = ospath::realpath(&start);
    let root = ospath::realpath(root_dir);
    while current.starts_with(&root) {
        if IGNORE_MARKERS
            .iter()
            .any(|marker| ospath::exists(&ospath::join2(&current, marker)))
        {
            return true;
        }
        if current == root {
            break;
        }
        current = ospath::dirname(&current).to_string();
    }
    false
}

/// Name a `package.xml` in `path` declares; None without the file or the name.
fn get_package_name(path: &str) -> Option<String> {
    let xml_path = ospath::join2(path, "package.xml");
    if !ospath::exists(&xml_path) {
        return None;
    }
    paths::package_xml_name(Path::new(&xml_path)).filter(|name| !name.is_empty())
}

/// Packages below `root_dir` by directory, in the order the directories are listed; a directory holding an
/// ignore marker is left out with everything below it. Links to directories are not followed.
fn find_packages(root_dir: &str, packages: &mut IndexMap<String, String>) {
    let mut directories = Vec::new();
    let mut files = HashSet::new();
    let Ok(entries) = std::fs::read_dir(root_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        // A link to a directory counts as a directory that is not entered.
        let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
        let links_to_dir = !is_dir && entry.path().is_dir();
        if is_dir {
            directories.push(name);
        } else if !links_to_dir {
            files.insert(name);
        }
    }
    if IGNORE_MARKERS.iter().any(|marker| files.contains(*marker)) {
        return;
    }
    if files.contains("package.xml") {
        if let Some(name) = get_package_name(root_dir) {
            packages.insert(ospath::realpath(root_dir), name);
        }
    }
    for directory in directories {
        find_packages(&ospath::join2(root_dir, &directory), packages);
    }
}

/// Install prefixes of the workspace: one per package when isolated, the install base when merged.
fn install_prefixes(install_base: &str, is_isolated: bool) -> Vec<String> {
    if !is_isolated {
        return vec![install_base.to_string()];
    }
    match ospath::sorted_listdir(install_base) {
        Ok(entries) => entries.iter().map(|entry| ospath::join2(install_base, entry)).collect(),
        Err(_) => Vec::new(),
    }
}

/// Share directories of packages registered in the ament resource index; earlier prefixes win.
fn indexed_packages(prefixes: &[String]) -> IndexMap<String, String> {
    let mut packages = IndexMap::new();
    for prefix in prefixes {
        let Ok(names) = ospath::sorted_listdir(&ospath::join2(prefix, AMENT_PACKAGES_INDEX)) else {
            continue;
        };
        for name in names {
            let share = ospath::join(prefix, &["share", &name]);
            packages.entry(name).or_insert(share);
        }
    }
    packages
}

/// Content of a design file: a mapping that declares its format; None for any other YAML file.
fn parse_design_file(filepath: &str) -> Result<Option<Value>, ()> {
    let text = std::fs::read_to_string(filepath).map_err(|_| ())?;
    let content = yaml::load(&text, Flavor::Safe).map_err(|_| ())?;
    let is_design = content
        .as_map()
        .is_some_and(|map| !map.is_empty() && map.contains_key("autoware_system_design_format"));
    Ok(is_design.then_some(content))
}

fn infer_type(filename: &str) -> &'static str {
    if filename.ends_with(".node.yaml") {
        "node"
    } else if filename.ends_with(".module.yaml") {
        "module"
    } else if filename.ends_with("system.yaml") {
        "system"
    } else if filename.ends_with("parameter_set.yaml") {
        "parameter_set"
    } else {
        "unknown"
    }
}

fn is_target_design_file(filename: &str) -> bool {
    infer_type(filename) != "unknown"
}

/// Manifest entry for a path: anchor-relative when inside the anchor, absolute otherwise.
fn to_manifest_path(path: &str, anchor: Option<&str>) -> String {
    let Some(anchor) = anchor.filter(|anchor| !anchor.is_empty()) else {
        return path.to_string();
    };
    let relative = ospath::relpath(path, anchor);
    if relative == ".." || relative.starts_with("../") {
        return path.to_string();
    }
    relative
}

/// Workspace source root above `start_path`: the path up to its first `src` part, else the `src` of (or) the
/// first directory above that holds `build` and `install`, else the path itself.
fn find_source_root(start_path: &str) -> String {
    let path = ospath::realpath(start_path);
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    if let Some(index) = parts.iter().position(|part| *part == "src") {
        return format!("/{}", parts[..=index].join("/"));
    }
    let mut current = path.clone();
    while current != "/" && !current.is_empty() {
        if ospath::exists(&ospath::join2(&current, "build")) && ospath::exists(&ospath::join2(&current, "install")) {
            let source = ospath::join2(&current, "src");
            return if ospath::exists(&source) { source } else { current };
        }
        current = ospath::dirname(&current).to_string();
    }
    path
}

/// Top-level workspace directory holding `start_path`; None outside the workspace or at its root.
fn layer_root(start_path: &str, workspace_root: Option<&str>) -> Option<String> {
    let workspace_root = workspace_root.filter(|root| !root.is_empty())?;
    let root = ospath::realpath(workspace_root);
    let relative = ospath::relpath(&ospath::realpath(start_path), &root);
    if relative == "." || relative == ".." || relative.starts_with("../") {
        return None;
    }
    let first = relative.split('/').next().unwrap_or_default();
    Some(ospath::join2(&root, first))
}

/// True when `path` is `root` or inside it, as written or with symbolic links resolved.
///
/// A package linked into `src` resolves to a target outside the workspace, so the path as written counts too.
fn holds(root: &str, path: &str) -> bool {
    let resolvers: [fn(&str) -> String; 2] = [ospath::abspath, ospath::realpath];
    resolvers.iter().any(|resolve| {
        let relative = ospath::relpath(&resolve(path), &resolve(root));
        relative != ".." && !relative.starts_with("../")
    })
}

/// Directories to scan, the deploying package first; a root nested in an earlier one is dropped.
fn scan_roots(candidates: &[Option<&str>]) -> Vec<String> {
    let mut roots: Vec<String> = Vec::new();
    for root in candidates.iter().flatten().filter(|root| !root.is_empty()) {
        let root = ospath::realpath(root);
        if roots
            .iter()
            .any(|previous| &root == previous || root.starts_with(&format!("{previous}/")))
        {
            continue;
        }
        roots.push(root);
    }
    roots
}

/// Name of the innermost package containing `path`, searched no higher than `scan_root`.
fn owning_package<'a>(path: &str, scan_root: &str, pkg_paths: &'a IndexMap<String, String>) -> Option<&'a str> {
    let mut current = ospath::dirname(path).to_string();
    while current == scan_root || current.starts_with(&format!("{scan_root}/")) {
        if let Some(name) = pkg_paths.get(&current) {
            return Some(name);
        }
        if current == scan_root {
            break;
        }
        current = ospath::dirname(&current).to_string();
    }
    None
}

/// `*.yaml` files below `root`, sorted; names starting with a dot are skipped and links to directories are
/// followed, as a recursive glob does.
fn yaml_files(root: &str) -> Vec<String> {
    fn walk(directory: &str, found: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(directory) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let path = ospath::join2(directory, &name);
            if name.ends_with(".yaml") {
                found.push(path.clone());
            }
            if entry.path().is_dir() {
                walk(&path, found);
            }
        }
    }
    let mut found = Vec::new();
    walk(root, &mut found);
    found.sort();
    found
}

/// Package a node design file names in its launch configuration, which then owns the file.
///
/// Only a mapping names one. Any other value is read as the membership test of the Python collector read it:
/// a text or a list without "package" names none, anything else stops the collection.
fn launch_package(content: &Value) -> Result<Option<&Value>, String> {
    let Some(launch) = content.get("launch") else {
        return Ok(None);
    };
    let names_package = match launch {
        Value::Map(map) => return Ok(map.get("package")),
        Value::Str(text) => text.contains("package"),
        Value::List(items) => items.iter().any(|item| item.as_str() == Some("package")),
        _ => true,
    };
    if names_package {
        return Err(format!("'launch' of a design file is no mapping: {}", launch.py_repr()));
    }
    Ok(None)
}

fn write_yaml(path: &str, data: &Value) -> Result<(), String> {
    std::fs::write(path, yaml::dump(data, &DumpOptions::default())).map_err(|error| format!("{path}: {error}"))
}

fn collect(args: &Args) -> Result<(), String> {
    let start_path = args.positional("start_path");
    let install_prefix = args.positional("install_prefix");
    let anchor = args
        .option("--anchor")
        .filter(|anchor| !anchor.is_empty())
        .map(ospath::realpath);
    let anchor = anchor.as_deref();

    // colcon run from another directory puts the build tree outside the sources, so the given root does not
    // hold the package. The root is then derived from the package path.
    let given_root = args.option("--workspace-root").filter(|root| !root.is_empty());
    let (workspace_root, source_root) = match given_root {
        Some(root) if holds(root, start_path) => {
            let workspace_root = ospath::realpath(root);
            let source_root = ospath::join2(&workspace_root, "src");
            (Some(workspace_root), source_root)
        }
        _ => {
            if let Some(root) = given_root {
                print_out(format!(
                    "Workspace root {root} does not hold {start_path}, deriving it from the package"
                ));
            }
            let source_root = find_source_root(start_path);
            let workspace_root =
                (ospath::basename(&source_root) == "src").then(|| ospath::dirname(&source_root).to_string());
            (workspace_root, source_root)
        }
    };

    // Scope of the build: the deploying package, the workspace layer holding it, and the source root.
    let layer = layer_root(start_path, workspace_root.as_deref());
    let roots = scan_roots(&[Some(start_path), layer.as_deref(), Some(&source_root)]);
    let output_dir = ospath::abspath(args.positional("output_dir"));

    let mut pkg_paths: IndexMap<String, String> = IndexMap::new();
    for root in &roots {
        print_out(format!("Scanning: {root}"));
        let mut found = IndexMap::new();
        find_packages(root, &mut found);
        for (directory, name) in found {
            pkg_paths.entry(directory).or_insert(name);
        }
    }
    print_out(format!("Found {} packages", pkg_paths.len()));

    // The name of the current package tells the install layout (isolated or merged).
    let current_pkg_name = get_package_name(start_path);
    let is_source_mode = match args.option("--package-map-mode") {
        Some("source") => true,
        Some("install") | None => false,
        Some(other) => {
            return Err(format!(
                "--package-map-mode: invalid choice: '{other}' (choose from 'install', 'source')"
            ))
        }
    };
    let mut is_isolated = false;
    let mut install_base = install_prefix.to_string();
    let clean_prefix = install_prefix.trim_end_matches('/');
    if is_source_mode {
        print_out("Detected source package_map mode (CI/no-build)");
    } else if Some(ospath::basename(clean_prefix)) == current_pkg_name.as_deref() {
        is_isolated = true;
        install_base = ospath::dirname(clean_prefix).to_string();
        print_out(format!("Detected isolated install layout. Base: {install_base}"));
    } else {
        print_out(format!(
            "Detected merged install layout (or non-standard). Prefix: {install_base}"
        ));
    }

    let mut pkg_files: IndexMap<String, Vec<String>> = IndexMap::new();
    let mut yaml_parse_errors: Vec<String> = Vec::new();
    let mut seen_files: HashSet<String> = HashSet::new();
    for root in &roots {
        for yaml_file in yaml_files(root) {
            let yaml_file_abs = ospath::realpath(&yaml_file);
            if !seen_files.insert(yaml_file_abs.clone()) {
                continue;
            }
            if !is_target_design_file(ospath::basename(&yaml_file_abs)) {
                continue;
            }
            if is_ignored_path(&yaml_file_abs, root) {
                continue;
            }
            // The content is a hard requirement of a design file.
            let content = match parse_design_file(&yaml_file_abs) {
                Ok(Some(content)) => content,
                Ok(None) => continue,
                Err(()) => {
                    yaml_parse_errors.push(yaml_file_abs);
                    continue;
                }
            };
            // A node design file names its package itself.
            let target_pkg = match launch_package(&content)? {
                Some(package) if package.truthy() => package.py_str(),
                // A package given as an empty value leaves the file out.
                Some(_) => continue,
                None => match owning_package(&yaml_file_abs, root, &pkg_paths) {
                    Some(package) if !package.is_empty() => package.to_string(),
                    _ => continue,
                },
            };
            pkg_files.entry(target_pkg).or_default().push(yaml_file_abs);
        }
    }

    if !yaml_parse_errors.is_empty() {
        yaml_parse_errors.sort();
        yaml_parse_errors.dedup();
        let listed: Vec<String> = yaml_parse_errors.iter().map(|path| format!("- {path}")).collect();
        return Err(format!("Corrupted YAML design files detected:\n{}", listed.join("\n")));
    }

    print_out(format!("Found system descriptions in {} packages", pkg_files.len()));

    if !ospath::exists(&output_dir) {
        std::fs::create_dir_all(&output_dir).map_err(|error| format!("{output_dir}: {error}"))?;
    }

    // The package map covers every package of the workspace.
    let mut package_map = Map::new();
    let mut source_map = Map::new();
    for (pkg_src_path, pkg_name) in &pkg_paths {
        if !source_map.contains_key(pkg_name) {
            source_map.insert(pkg_name, to_manifest_path(pkg_src_path, anchor));
        }
        let pkg_path = if is_source_mode {
            pkg_src_path.clone()
        } else if is_isolated {
            ospath::join(&install_base, &[pkg_name, "share", pkg_name])
        } else {
            ospath::join(install_prefix, &["share", pkg_name])
        };
        package_map.insert(pkg_name, to_manifest_path(&pkg_path, anchor));
    }

    // On request, installed packages outside the scan roots resolve through the ament index: the workspace
    // install first, then AMENT_PREFIX_PATH in overlay order.
    if args.flag("--include-installed") && !is_source_mode {
        let mut prefixes = install_prefixes(&install_base, is_isolated);
        let ament_prefix_path = std::env::var("AMENT_PREFIX_PATH").unwrap_or_default();
        prefixes.extend(
            ament_prefix_path
                .split(':')
                .filter(|prefix| !prefix.is_empty())
                .map(str::to_string),
        );
        for (pkg_name, pkg_path) in indexed_packages(&prefixes) {
            if !package_map.contains_key(&pkg_name) {
                package_map.insert(pkg_name, to_manifest_path(&pkg_path, anchor));
            }
        }
    }

    let package_count = package_map.len();
    let package_map_path = ospath::join2(&output_dir, paths::PACKAGE_MAP_FILENAME);
    // source_map: source directory of each scanned package, read when its install share lacks a file.
    let mut package_map_data = Map::new();
    package_map_data.insert("package_map", package_map);
    package_map_data.insert("source_map", source_map);
    if let Some(anchor) = anchor {
        package_map_data.insert(paths::WORKSPACE_ROOT_KEY, anchor);
    }
    write_yaml(&package_map_path, &Value::Map(package_map_data))?;
    print_out(format!("Generated {package_map_path} with {package_count} packages"));

    // One manifest for each package with design files.
    for (pkg, files) in &pkg_files {
        let manifest_path = ospath::join2(&output_dir, &format!("{pkg}.yaml"));
        let entries: Vec<Value> = files
            .iter()
            .map(|file| (file, infer_type(ospath::basename(file))))
            .filter(|(_, design_type)| *design_type != "unknown")
            .map(|(file, design_type)| vmap! {"path" => to_manifest_path(file, anchor), "type" => design_type})
            .collect();
        write_yaml(
            &manifest_path,
            &vmap! {"package_name" => pkg, "deploy_config_files" => Value::List(entries)},
        )?;
        print_out(format!("Generated {manifest_path}"));
    }
    Ok(())
}

pub fn run(arguments: &[String]) -> ExitCode {
    let args = match spec().parse(arguments) {
        Ok(args) => args,
        Err(Stop::Help(text)) => {
            println!("{text}");
            return ExitCode::SUCCESS;
        }
        Err(Stop::Usage(text)) => {
            eprintln!("{text}");
            return ExitCode::from(2);
        }
    };
    if let Some(log_file) = args.option("--log-file") {
        if let Err(error) = awsd_base::log::set_log_file(Path::new(log_file), false, false) {
            eprintln!("awsd collect: cannot write the log file {log_file}: {error}");
            return ExitCode::FAILURE;
        }
    }
    match collect(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            awsd_base::log::print_err(format!("awsd collect: {message}"));
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use awsd_base::paths::{canonical_path, resolve_manifest_path};

    use super::*;

    /// A directory of a test, as text.
    fn tmp_path(name: &str) -> String {
        let directory = std::env::temp_dir().join(format!("awsd-collect-{}-{name}", std::process::id()));
        directory.to_str().expect("path").to_string()
    }

    #[test]
    fn test_to_manifest_path_relativizes_inside_anchor() {
        let tmp_path = tmp_path("inside");
        let target = ospath::join(&tmp_path, &["pkg_a", "x.yaml"]);
        assert_eq!(
            to_manifest_path(&target, Some(&tmp_path)),
            ospath::join("pkg_a", &["x.yaml"])
        );
    }

    #[test]
    fn test_to_manifest_path_keeps_paths_outside_anchor_absolute() {
        let outside = "/opt/elsewhere/x.yaml";
        assert_eq!(to_manifest_path(outside, Some(&tmp_path("outside"))), outside);
    }

    #[test]
    fn test_to_manifest_path_without_anchor_is_identity() {
        assert_eq!(to_manifest_path("/ws/pkg_a/x.yaml", None), "/ws/pkg_a/x.yaml");
    }

    #[test]
    fn test_manifest_round_trip() {
        let tmp_path = tmp_path("round_trip");
        let target = ospath::join(&tmp_path, &["pkg_a", "x.yaml"]);
        let entry = to_manifest_path(&target, Some(&tmp_path));
        assert_eq!(resolve_manifest_path(&entry, &tmp_path), canonical_path(&target));
    }
}
