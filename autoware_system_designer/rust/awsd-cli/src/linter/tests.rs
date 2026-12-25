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

//! Tests of `lint_files`: what the linter reports for design files of each kind.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use awsd_schema::SemanticVersion;

use super::report::LintIssue;
use super::structure_linter::StructureLinter;
use super::{lint_files, lint_files_with, LintResult};

/// A directory of its own for each call: the parser cache keys a file by its path, mtime and size.
fn directory(name: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("awsd-lint-test-{}-{number}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn fixture(case_name: &str, file: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../test/fixtures/designs")
        .join(case_name)
        .join(file);
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// The text with `old` replaced by `new`; `old` is in the text.
fn edit(text: &str, old: &str, new: &str) -> String {
    assert!(text.contains(old), "{old:?} is not in the text");
    text.replace(old, new)
}

fn write(name: &str, text: &str) -> String {
    let path = directory("file").join(name);
    std::fs::write(&path, text).unwrap();
    path.to_str().unwrap().to_string()
}

fn lint_file(path: &str) -> LintResult {
    let mut results = lint_files(&[path.to_string()]);
    assert_eq!(results.len(), 1);
    results.remove(0)
}

fn lint(name: &str, text: &str) -> LintResult {
    lint_file(&write(name, text))
}

fn messages(issues: &[LintIssue]) -> Vec<&str> {
    issues.iter().map(|issue| issue.message.as_str()).collect()
}

fn remove(path: &str) {
    let _ = std::fs::remove_dir_all(Path::new(path).parent().unwrap());
}

// ---- test_format_version.py ------------------------------------------------------------------------------

fn probe_node(version: &str, extra: &str) -> String {
    write(
        "Probe.node.yaml",
        &format!(
            "autoware_system_design_format: {version}\n\
             name: Probe.node\n\
             package:\n  name: probe_pkg\n  provider: dummy\n\
             launch:\n  executable: probe_node\n\
             subscribers: []\npublishers: []\nparam_files: []\nparam_values: []\nprocesses: []\n{extra}"
        ),
    )
}

/// The lint of a file by a tool that supports format 0.4.1.
fn lint_supported_0_4_1(path: &str) -> LintResult {
    let structure_linter = StructureLinter::supporting(SemanticVersion::new(0, 4, 1));
    let mut results = lint_files_with(&structure_linter, &[path.to_string()]);
    assert_eq!(results.len(), 1);
    remove(path);
    results.remove(0)
}

#[test]
fn test_schema_errors_of_a_newer_file_carry_the_upgrade_hint() {
    let result = lint_supported_0_4_1(&probe_node("0.4.2", "unknown_field: 1\n"));

    let messages_of_errors = messages(&result.errors);
    assert!(!messages_of_errors.is_empty());
    assert!(messages_of_errors
        .iter()
        .all(|message| message.contains("upgrade autoware_system_designer")));
    assert!(result
        .warnings
        .iter()
        .any(|warning| warning.message.contains("newer than the supported")));
    assert!(messages_of_errors[0].starts_with(
        "Additional properties are not allowed ('unknown_field' was unexpected) [declared format 0.4.2 is newer \
         than the supported 0.4.1; upgrade autoware_system_designer] (source= "
    ));
}

#[test]
fn test_schema_errors_of_a_supported_file_carry_no_upgrade_hint() {
    let result = lint_supported_0_4_1(&probe_node("0.4.1", "unknown_field: 1\n"));

    let messages_of_errors = messages(&result.errors);
    assert!(!messages_of_errors.is_empty());
    assert!(!messages_of_errors
        .iter()
        .any(|message| message.contains("upgrade autoware_system_designer")));
}

#[test]
fn test_schema_of_a_v_prefixed_version_is_the_canonical_one() {
    let result = lint_supported_0_4_1(&probe_node("v0.4.1", ""));

    assert_eq!(result.errors, []);
}

// ---- test_debug_nodes.py ---------------------------------------------------------------------------------

#[test]
fn test_debug_substitution_names_debug_outputs() {
    let cases: [(&[(&str, &str)], &str); 2] = [
        (
            &[("${debug markers}", "${debug trajectory}")],
            "which are no debug outputs of the node",
        ),
        (
            &[("${debug markers}", "${debug}"), ("    debug: true\n", "")],
            "switches no debug output",
        ),
    ];
    for (edits, message) in cases {
        let mut node = fixture("debug", "debug_pkg/Planner.node.yaml");
        for (old, new) in edits {
            node = edit(&node, old, new);
        }

        let path = write("Planner.node.yaml", &node);
        let result = lint_file(&path);
        assert!(
            result.errors.iter().any(|error| error.message.contains(message)),
            "{message}: {:?}",
            result.errors
        );
        remove(&path);
    }
}

#[test]
fn test_debug_node_with_a_global_output_is_rejected() {
    let node = edit(
        &fixture("debug", "debug_pkg/Visualizer.node.yaml"),
        "    message_type: std_msgs/msg/String\n\nparam_files",
        "    message_type: std_msgs/msg/String\n    global: /image\n\nparam_files",
    );

    let path = write("Visualizer.node.yaml", &node);
    let result = lint_file(&path);
    assert!(result
        .errors
        .iter()
        .any(|error| error.message.contains("A debug node publishes no global topic")));
    remove(&path);
}

fn lint_system(debug_level: &str) -> Vec<String> {
    let path = write(
        "Probe.system.yaml",
        &format!(
            "autoware_system_design_format: 0.5.0\n\
             name: Probe.system\n\
             debug_level: {debug_level}\n\
             modes:\n  - name: lab\n\
             components: []\nconnections: []\n\
             lab:\n  override:\n    debug_level: {debug_level}\n"
        ),
    );
    let result = lint_file(&path);
    remove(&path);
    result.errors.into_iter().map(|error| error.message).collect()
}

#[test]
fn test_lint_accepts_the_debug_levels() {
    for debug_level in ["off", "local", "full", "\"off\""] {
        assert_eq!(lint_system(debug_level), Vec::<String>::new(), "{debug_level}");
    }
}

#[test]
fn test_lint_rejects_an_unknown_debug_level() {
    assert!(!lint_system("verbose").is_empty());
}

// ---- test_design_only_node.py ----------------------------------------------------------------------------

fn design_only_errors(launch: &str, version: &str) -> Vec<String> {
    let path = write(
        "Probe.node.yaml",
        &format!(
            "autoware_system_design_format: {version}\n\
             name: Probe.node\n\
             package:\n  name: tools_pkg\n\
             launch:\n{launch}\
             subscribers: []\npublishers: []\nparam_files: []\nparam_values: []\nprocesses: []\n"
        ),
    );
    let result = lint_file(&path);
    remove(&path);
    result.errors.into_iter().map(|error| error.message).collect()
}

#[test]
fn test_lint_accepts_design_only_without_provider_or_processes() {
    assert_eq!(
        design_only_errors("  launch_state: design_only\n", "0.5.0"),
        Vec::<String>::new()
    );
}

#[test]
fn test_lint_rejects_a_launch_setting_on_a_design_only_node() {
    for setting in ["executable: probe_node", "container_target: /container"] {
        let errors = design_only_errors(&format!("  launch_state: design_only\n  {setting}\n"), "0.5.0");

        assert!(
            errors.iter().any(|message| message.contains("launches nothing")),
            "{setting}: {errors:?}"
        );
    }
}

#[test]
fn test_lint_requires_a_provider_for_a_built_node() {
    let errors = design_only_errors("  executable: probe_node\n", "0.5.0");

    assert!(errors.iter().any(|message| message.contains("'provider' is required")));
}

#[test]
fn test_lint_keeps_provider_in_the_schema_of_earlier_formats() {
    let errors = design_only_errors("  executable: probe_node\n", "0.4.1");

    assert_eq!(errors.iter().filter(|message| message.contains("provider")).count(), 1);
}

// ---- test_global_parameters.py ---------------------------------------------------------------------------

fn lint_variant_system(rule: &str) -> LintResult {
    let path = write(
        "Variant.system.yaml",
        &format!("autoware_system_design_format: 0.5.0\nname: Variant.system\nbase: Global.system\n{rule}"),
    );
    let result = lint_file(&path);
    remove(&path);
    result
}

#[test]
fn test_lint_checks_global_parameter_rules() {
    let cases = [
        (
            "override:\n  global_parameters:\n    param_values:\n      - value: 1\n",
            "'name' is a required property",
        ),
        (
            "override:\n  global_parameters:\n    params: []\n",
            "'params' was unexpected",
        ),
    ];
    for (rule, message) in cases {
        let result = lint_variant_system(rule);
        assert!(
            result.errors.iter().any(|error| error.message.contains(message)),
            "{message}: {:?}",
            result.errors
        );
    }
}

#[test]
fn test_lint_checks_global_parameter_removal() {
    // The message of the anyOf error names no single cause; its location does.
    let result =
        lint_variant_system("default:\n  remove:\n    global_parameters:\n      param_values:\n        - nam: x\n");

    assert!(result
        .errors
        .iter()
        .any(|error| error.yaml_path.as_deref() == Some("/default/remove/global_parameters/param_values/0")));
}

// ---- test_observations.py --------------------------------------------------------------------------------

fn lint_messages(name: &str, text: &str) -> Vec<String> {
    let path = write(name, text);
    let result = lint_file(&path);
    remove(&path);
    result
        .errors
        .into_iter()
        .chain(result.warnings)
        .map(|issue| issue.message)
        .collect()
}

#[test]
fn test_lint_checks_the_observed_substitutions() {
    let source = fixture("observation", "observation_pkg/Recorder.node.yaml");
    let messages = lint_messages(
        "Recorder.node.yaml",
        &edit(
            &source,
            "default: ${observed message_type_list}",
            "default: ${observed message_type}",
        ),
    );
    assert!(messages.iter().any(|m| m.contains("not both")), "{messages:?}");
    let messages = lint_messages(
        "Recorder.node.yaml",
        &edit(
            &source,
            "default: ${observed topic_list}",
            "default: x${observed topic_list}",
        ),
    );
    assert!(messages
        .iter()
        .any(|m| m.contains("'${observed topic_list}' is a list")));
    let messages = lint_messages(
        "Recorder.node.yaml",
        &edit(
            &source,
            "default: ${observed topic_list}",
            "default: ${observed topics}",
        ),
    );
    assert!(messages.iter().any(|m| m.contains("'${observed topics}' is unknown")));
}

#[test]
fn test_lint_checks_the_observations() {
    let source = fixture("observation", "observation_pkg/Logging.parameter_set.yaml");
    let messages = lint_messages(
        "Logging.parameter_set.yaml",
        &edit(&source, "/logging/monitor", "/logging/*"),
    );
    assert!(messages.iter().any(|m| m.contains("is a pattern")), "{messages:?}");
    let messages = lint_messages(
        "Logging.parameter_set.yaml",
        &edit(&source, "/logging/monitor", "/logging/recorder"),
    );
    assert!(messages.iter().any(|m| m.contains("has two observations")));
    let messages = lint_messages(
        "Logging.parameter_set.yaml",
        &edit(&source, "namespace: /perception", "namespace: x"),
    );
    assert!(messages.iter().any(|m| m.contains("no absolute path")));
}

// ---- what `lint_files` itself does -----------------------------------------------------------------------

const MISSING_VERSION: &str =
    "Missing 'autoware_system_design_format' field. Consider adding 'autoware_system_design_format: 0.5.0'.";

#[test]
fn a_file_without_an_entity_extension_is_reported_and_still_linted() {
    let result = lint("notes.yaml", "name: Notes.node\n");

    assert_eq!(
        messages(&result.errors),
        [
            "File does not have a valid entity extension. Expected one of: .node.yaml, .module.yaml, \
             .system.yaml, .parameter_set.yaml, .ee_architecture.yaml, .device.yaml",
            "Invalid file name format: Invalid entity name format: 'notes'. Expected format: 'name.type'",
        ]
    );
    assert_eq!(
        result.warnings,
        [LintIssue {
            message: MISSING_VERSION.to_string(),
            line: None,
            column: None,
            yaml_path: Some("/autoware_system_design_format".to_string()),
        }]
    );
    remove(&result.file_path);
}

#[test]
fn a_file_that_does_not_load_is_reported_by_each_linter_that_reads_it() {
    let path = directory("missing").join("Missing.node.yaml");
    let path = path.to_str().unwrap();
    let result = lint_file(path);

    let message = format!("Failed to load YAML file: Configuration file not found: {path}");
    assert_eq!(messages(&result.errors), [message.as_str(), message.as_str()]);
    assert_eq!(result.warnings, []);
    remove(path);
}

#[test]
fn the_issues_of_an_experimental_file_are_warnings() {
    let result = lint("Unit.device.yaml", "name: Unit.device\nbogus: [\n");
    let message = format!(
        "Failed to load YAML file: Failed to parse YAML file {}: while parsing a flow node\n\
         expected the node content, but found '<stream end>'\n  in \"<unicode string>\", line 3, column 1:\n    \
         \n    ^",
        result.file_path
    );
    assert_eq!(result.errors, []);
    assert_eq!(messages(&result.warnings), [message.as_str(), message.as_str()]);
    remove(&result.file_path);

    let result = lint(
        "Arch.ee_architecture.yaml",
        "autoware_system_design_format: 0.5.0\nname: lower.ee_architecture\nbase: 5\n",
    );
    assert_eq!(result.errors, []);
    assert_eq!(result.warnings.len(), 2);
    assert_eq!(
        result.warnings[0].message,
        "File name 'Arch' should be snake_case or 'OriginalName_snake_variant' for variant config"
    );
    let mismatch = &result.warnings[1];
    assert!(mismatch
        .message
        .starts_with("Entity name 'lower' does not match file name 'Arch'. (source= "));
    assert!(mismatch
        .message
        .ends_with("Arch.ee_architecture.yaml:2:7  yaml_path=/name)"));
    assert_eq!(
        (mismatch.line, mismatch.column, mismatch.yaml_path.as_deref()),
        (Some(2), Some(7), Some("/name"))
    );
    remove(&result.file_path);
}

#[test]
fn a_document_that_is_no_mapping_ends_in_the_error_of_the_operation_it_fails() {
    let result = lint("List.node.yaml", "- name\n");
    assert_eq!(
        messages(&result.errors),
        [
            "Error validating entity name: list indices must be integers or slices, not str",
            "Unexpected error during linting: list indices must be integers or slices, not str",
        ]
    );
    assert_eq!(messages(&result.warnings), [MISSING_VERSION]);
    remove(&result.file_path);

    let result = lint("Number.module.yaml", "42\n");
    assert_eq!(
        messages(&result.errors),
        ["Unexpected error during linting: argument of type 'int' is not iterable"]
    );
    assert_eq!(messages(&result.warnings), [MISSING_VERSION]);
    remove(&result.file_path);
}
