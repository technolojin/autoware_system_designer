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

//! Selection among the definitions declaring one name: the anchor, the deployment package and the referrer.

mod common;

use std::path::Path;
use std::rc::Rc;

use awsd_base::log;
use awsd_base::paths::canonical_path;
use awsd_base::ErrorKind;
use awsd_model::parser::deployment_parser::normalize_system_name;
use awsd_model::registry::config_registry::{package_distance, ConfigRegistry, RegistryOptions};
use indexmap::IndexMap;

use common::front_end::finalize_selection_policy;
use common::{duplicate_workspace, text, write, write_node, write_system, DuplicateWorkspace, TempDir};

fn registry_of(
    files: &[String],
    file_package_map: &IndexMap<String, String>,
    anchor_dir: Option<&Path>,
) -> ConfigRegistry {
    ConfigRegistry::new(
        files,
        RegistryOptions {
            file_package_map: file_package_map.clone(),
            anchor_dir: anchor_dir.map(text),
            ..Default::default()
        },
    )
    .unwrap()
}

fn registry(workspace: &DuplicateWorkspace, anchor_dir: Option<&Path>) -> ConfigRegistry {
    registry_of(&workspace.file_paths, &workspace.file_package_map, anchor_dir)
}

fn file_of(config: &awsd_model::model::config::Config) -> String {
    text(&config.file_path)
}

fn used_duplicates(registry: &ConfigRegistry) -> Vec<String> {
    registry
        .used_duplicates()
        .iter()
        .map(|group| group.full_name.clone())
        .collect()
}

fn parent(path: &str) -> String {
    text(Path::new(path).parent().unwrap())
}

#[test]
fn test_anchor_proximity_selects_the_near_candidate() {
    let tmp = TempDir::new("anchor_proximity");
    let workspace = duplicate_workspace(tmp.path());
    let registry = registry(&workspace, Some(&workspace.pkg_b));
    let node = registry.get_node("Demo", None).unwrap();
    assert_eq!(file_of(&node), workspace.node_b);
}

#[test]
fn test_preferred_package_beats_proximity() {
    let tmp = TempDir::new("preferred_package");
    let workspace = duplicate_workspace(tmp.path());
    let registry = registry(&workspace, Some(&workspace.pkg_b));
    registry.set_deployment_package_name(Some("pkg_a".to_string()));
    let node = registry.get_node("Demo", None).unwrap();
    assert_eq!(file_of(&node), workspace.node_a);
}

#[test]
fn test_symlinked_anchor_ranks_against_real_candidate_paths() {
    let tmp = TempDir::new("symlinked_anchor");
    let workspace = duplicate_workspace(&tmp.join("root"));
    let link = tmp.join("ws_link");
    std::os::unix::fs::symlink(&workspace.root, &link).unwrap();
    let registry = registry(&workspace, Some(&link.join("pkg_b")));
    let node = registry.get_node("Demo", None).unwrap();
    assert_eq!(file_of(&node), workspace.node_b);
}

fn make_package(root: &Path) -> &Path {
    write(&root.join("package.xml"), "<package><name>x</name></package>");
    root
}

#[test]
fn test_package_distance_ignores_intra_package_layout() {
    let tmp = TempDir::new("intra_package");
    let package_dir = tmp.join("src/launcher/pkg");
    let pkg = make_package(&package_dir);
    let anchor = pkg.join("design/system");
    let shallow = pkg.join("design/a.node.yaml");
    let deep = pkg.join("design/system/deep/er/b.node.yaml");
    std::fs::create_dir_all(&anchor).unwrap();
    write(&shallow, "");
    write(&deep, "");
    assert_eq!(package_distance(&text(&anchor), &text(&shallow)), 0);
    assert_eq!(package_distance(&text(&anchor), &text(&deep)), 0);
}

#[test]
fn test_package_distance_follows_repository_layout() {
    let tmp = TempDir::new("repository_layout");
    let anchor_dir = tmp.join("src/launcher/autoware_launch/designs");
    let anchor_pkg = make_package(&anchor_dir);
    let sibling_dir = tmp.join("src/launcher/autoware_launch/other");
    let sibling = make_package(&sibling_dir).join("design/x.node.yaml");
    let far_dir = tmp.join("src/universe/autoware_universe/perception/pkg");
    let far = make_package(&far_dir).join("x.node.yaml");
    write(&sibling, "");
    write(&far, "");
    let anchor = anchor_pkg.join("design/system");
    std::fs::create_dir_all(&anchor).unwrap();
    assert_eq!(package_distance(&text(&anchor), &text(&sibling)), 2);
    assert_eq!(package_distance(&text(&anchor), &text(&far)), 7);
}

#[test]
fn test_iter_used_configs_yields_only_resolved_selections() {
    let tmp = TempDir::new("iter_used");
    let workspace = duplicate_workspace(tmp.path());
    let registry = registry(&workspace, Some(&workspace.pkg_b));
    assert!(registry.iter_used_configs().is_empty());
    let node_group = Rc::clone(&registry.entities["Demo.node"]);
    node_group.choose(&registry.selection_policy(), None).unwrap();
    assert!(registry.iter_used_configs().is_empty());
    registry.get_node("Demo", None).unwrap();
    let used: Vec<String> = registry
        .iter_used_configs()
        .iter()
        .map(|config| file_of(config))
        .collect();
    assert_eq!(used, [workspace.node_b.clone()]);
    assert!(!registry.system_group("Tiny").unwrap().used());
}

#[test]
fn test_system_group_accepts_short_and_full_names() {
    let tmp = TempDir::new("system_group");
    let workspace = duplicate_workspace(tmp.path());
    let registry = registry(&workspace, None);
    let short = registry.system_group("Tiny").unwrap();
    let full = registry.system_group("Tiny.system").unwrap();
    assert!(Rc::ptr_eq(&short, &full));
    assert!(registry.system_group("Missing").is_none());
}

#[test]
fn test_finalize_selection_policy_pins_anchor_and_package_for_bare_names() {
    let tmp = TempDir::new("finalize_pins");
    let workspace = duplicate_workspace(tmp.path());
    let registry = registry(&workspace, None);
    assert_eq!(registry.anchor_dir(), None);
    finalize_selection_policy("Tiny.system", &registry, &workspace.file_package_map).unwrap();
    assert_eq!(registry.anchor_dir(), Some(parent(&workspace.system_a)));
    assert_eq!(registry.deployment_package_name().as_deref(), Some("pkg_a"));
    let node = registry.get_node("Demo", None).unwrap();
    assert_eq!(file_of(&node), workspace.node_a);
}

#[test]
fn test_finalize_selection_policy_leaves_unknown_targets_untouched() {
    let tmp = TempDir::new("finalize_unknown");
    let workspace = duplicate_workspace(tmp.path());
    let registry = registry(&workspace, None);
    finalize_selection_policy("Missing.system", &registry, &workspace.file_package_map).unwrap();
    assert_eq!(registry.anchor_dir(), None);
    assert_eq!(registry.deployment_package_name(), None);
}

/// The workspace with a second definition of the system, in pkg_b.
fn with_second_system(workspace: &DuplicateWorkspace) -> (String, Vec<String>, IndexMap<String, String>) {
    let system_b = text(&write_system(&workspace.pkg_b, "Tiny", "Demo"));
    let mut file_package_map = workspace.file_package_map.clone();
    file_package_map.insert(system_b.clone(), "pkg_b".to_string());
    let mut files = workspace.file_paths.clone();
    files.push(system_b.clone());
    (system_b, files, file_package_map)
}

#[test]
fn test_finalize_selection_policy_prefers_the_deployment_package_system() {
    let tmp = TempDir::new("finalize_prefers");
    let workspace = duplicate_workspace(tmp.path());
    let (system_b, files, file_package_map) = with_second_system(&workspace);
    let registry = registry_of(&files, &file_package_map, None);
    registry.set_deployment_package_name(Some("pkg_b".to_string()));
    finalize_selection_policy("Tiny.system", &registry, &file_package_map).unwrap();
    assert_eq!(registry.anchor_dir(), Some(parent(&canonical_path(&system_b))));
    assert_eq!(file_of(&registry.get_system("Tiny", None).unwrap()), system_b);
}

#[test]
fn test_package_qualified_reference_overrides_ranking() {
    let tmp = TempDir::new("qualified_overrides");
    let workspace = duplicate_workspace(tmp.path());
    let registry = registry(&workspace, Some(&workspace.pkg_b));
    assert_eq!(
        file_of(&registry.get_node("pkg_a/Demo", None).unwrap()),
        workspace.node_a
    );
    assert_eq!(
        file_of(&registry.get_node("pkg_a/Demo.node", None).unwrap()),
        workspace.node_a
    );
    assert_eq!(file_of(&registry.get_node("Demo", None).unwrap()), workspace.node_b);
    let mut used: Vec<String> = registry
        .iter_used_configs()
        .iter()
        .map(|config| file_of(config))
        .collect();
    used.sort();
    let mut expected = vec![workspace.node_a.clone(), workspace.node_b.clone()];
    expected.sort();
    assert_eq!(used, expected);
}

#[test]
fn test_package_qualified_reference_is_not_a_used_duplicate() {
    let tmp = TempDir::new("qualified_not_used");
    let workspace = duplicate_workspace(tmp.path());
    let registry = registry(&workspace, None);
    registry.get_node("pkg_a/Demo.node", None).unwrap();
    assert!(used_duplicates(&registry).is_empty());
    registry.get_node("Demo.node", None).unwrap();
    assert_eq!(used_duplicates(&registry), ["Demo.node"]);
}

#[test]
fn test_name_declared_by_the_deployment_package_is_not_a_used_duplicate() {
    let tmp = TempDir::new("declared_by_deployment");
    let workspace = duplicate_workspace(tmp.path());
    let registry = registry(&workspace, Some(&workspace.pkg_b));
    registry.set_deployment_package_name(Some("pkg_a".to_string()));
    let (node, records) = log::capture(|| registry.get_node("Demo", None).unwrap());
    assert_eq!(file_of(&node), workspace.node_a);
    assert!(used_duplicates(&registry).is_empty());
    assert!(records
        .iter()
        .all(|record| !record.message.contains("Duplicate entity")));
}

#[test]
fn test_name_declared_twice_by_the_deployment_package_stays_a_used_duplicate() {
    let tmp = TempDir::new("declared_twice");
    let workspace = duplicate_workspace(tmp.path());
    let extra = text(&write_node(&workspace.pkg_a.join("extra"), "Demo", "pkg_a"));
    let mut files = workspace.file_paths.clone();
    files.push(extra.clone());
    let mut file_package_map = workspace.file_package_map.clone();
    file_package_map.insert(extra, "pkg_a".to_string());
    let registry = registry_of(&files, &file_package_map, None);
    registry.set_deployment_package_name(Some("pkg_a".to_string()));
    registry.get_node("Demo", None).unwrap();
    assert_eq!(used_duplicates(&registry), ["Demo.node"]);
}

#[test]
fn test_name_the_deployment_package_does_not_declare_stays_a_used_duplicate() {
    let tmp = TempDir::new("not_declared");
    let workspace = duplicate_workspace(tmp.path());
    let registry = registry(&workspace, Some(&workspace.pkg_b));
    registry.set_deployment_package_name(Some("pkg_c".to_string()));
    let (_, records) = log::capture(|| registry.get_node("Demo", None).unwrap());
    assert_eq!(used_duplicates(&registry), ["Demo.node"]);
    assert!(records.iter().any(|record| record.message.contains("Duplicate entity")));
}

#[test]
fn test_bare_reference_from_a_declaring_package_names_its_own_definition() {
    let tmp = TempDir::new("declaring_package");
    let workspace = duplicate_workspace(tmp.path());
    let registry = registry(&workspace, Some(&workspace.pkg_b));
    let (node, records) = log::capture(|| registry.get_node("Demo", Some("pkg_a")).unwrap());
    assert_eq!(file_of(&node), workspace.node_a);
    assert!(used_duplicates(&registry).is_empty());
    assert!(records
        .iter()
        .all(|record| !record.message.contains("Duplicate entity")));
}

#[test]
fn test_deployment_package_definition_beats_the_referring_package() {
    let tmp = TempDir::new("deployment_beats_referrer");
    let workspace = duplicate_workspace(tmp.path());
    let registry = registry(&workspace, None);
    registry.set_deployment_package_name(Some("pkg_b".to_string()));
    let node = registry.get_node("Demo", Some("pkg_a")).unwrap();
    assert_eq!(file_of(&node), workspace.node_b);
}

#[test]
fn test_bare_reference_from_an_undeclaring_package_stays_a_used_duplicate() {
    let tmp = TempDir::new("undeclaring_package");
    let workspace = duplicate_workspace(tmp.path());
    let registry = registry(&workspace, Some(&workspace.pkg_b));
    let node = registry.get_node("Demo", Some("pkg_c")).unwrap();
    assert_eq!(file_of(&node), workspace.node_b);
    assert_eq!(used_duplicates(&registry), ["Demo.node"]);
}

#[test]
fn test_package_qualified_reference_to_undeclaring_package_fails() {
    let tmp = TempDir::new("qualified_undeclaring");
    let workspace = duplicate_workspace(tmp.path());
    let registry = registry(&workspace, None);
    let error = registry.get_node("pkg_c/Demo.node", None).unwrap_err();
    assert_eq!(error.kind, ErrorKind::NodeConfiguration);
    assert_eq!(
        error.message,
        "Entity 'Demo.node' is not declared in package 'pkg_c'. Packages declaring it: ['pkg_a', 'pkg_b']"
    );
}

#[test]
fn test_finalize_selection_policy_follows_a_package_qualified_target() {
    let tmp = TempDir::new("finalize_qualified");
    let workspace = duplicate_workspace(tmp.path());
    let (system_b, files, file_package_map) = with_second_system(&workspace);
    let registry = registry_of(&files, &file_package_map, None);
    finalize_selection_policy("pkg_b/Tiny.system", &registry, &file_package_map).unwrap();
    assert_eq!(registry.deployment_package_name().as_deref(), Some("pkg_b"));
    assert_eq!(file_of(&registry.get_system("pkg_b/Tiny", None).unwrap()), system_b);
}

#[test]
fn test_normalize_system_name_keeps_the_package_qualifier() {
    assert_eq!(normalize_system_name("pkg_b/Tiny.system").unwrap(), "pkg_b/Tiny");
    assert_eq!(normalize_system_name("Tiny.system").unwrap(), "Tiny");
    assert_eq!(normalize_system_name("/abs/design/Tiny.system.yaml").unwrap(), "Tiny");
    assert_eq!(normalize_system_name("design/Tiny.system.yaml").unwrap(), "Tiny");
}

#[test]
fn a_lookup_hands_out_the_configuration_the_registry_holds() {
    let tmp = TempDir::new("one_configuration");
    let workspace = duplicate_workspace(tmp.path());
    let registry = registry(&workspace, None);
    let first = registry.get_system("Tiny", None).unwrap();
    let second = registry.get_system("pkg_a/Tiny.system", None).unwrap();
    assert!(Rc::ptr_eq(&first, &second));
    assert!(Rc::ptr_eq(&first, &registry.entities["Tiny.system"].candidates[0]));
    assert_eq!(registry.recorded_files(), [workspace.system_a.clone()]);
}
