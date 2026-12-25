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

//! The linter commands of `awsd`, run as a hook or a person runs them: `lint` on files and directories and
//! `lint-workspace`, their three report formats, their exit codes and their usage errors.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const PROBE: &str = "\
autoware_system_design_format: 0.5.0
name: Probe.node
package:
  name: probe_pkg
  provider: dummy
launch:
  executable: probe_node
subscribers: []
publishers: []
param_files: []
param_values: []
processes: []
";

const FAULTY: &str = "\
name: faulty.node
package:
  name: Probe-Pkg
  provider: dummy
launch:
  executable: probe_node
subscribers: []
publishers: []
param_files: []
param_values: []
processes: []
unknown_field: 1
";

const UNIT: &str = "autoware_system_design_format: 0.5.0\nname: Other.device\n";

const USAGE: &str = "usage: awsd lint [-h] [--format {human,json,github-actions}] [paths ...]\n";

/// The issues of the files of a test workspace, by the placeholder an expected report names each with.
const ISSUES: [(&str, &str); 6] = [
    (
        "{UNIT_MISMATCH}",
        "Entity name 'Other' does not match file name 'Unit'. (source= pkg/Unit.device.yaml:2:7  yaml_path=/name)",
    ),
    (
        "{NAME_MISMATCH}",
        "Entity name 'faulty' does not match file name 'Faulty'. (source= pkg/design/Faulty.node.yaml:1:7  \
         yaml_path=/name)",
    ),
    (
        "{REQUIRED}",
        "'inputs' is a required property (source= pkg/design/Faulty.node.yaml )",
    ),
    (
        "{PASCAL_CASE}",
        "Entity name 'faulty' should be in PascalCase format (e.g., 'DetectorA', 'MyModule')",
    ),
    (
        "{PACKAGE_NAME}",
        "Package name 'Probe-Pkg' should be in snake_case format (e.g., 'autoware_system_designer_demo_nodes', \
         'robot_state_publisher')",
    ),
    (
        "{NO_VERSION}",
        "Missing 'autoware_system_design_format' field. Consider adding 'autoware_system_design_format: 0.5.0'.",
    ),
];

/// An expected report with each placeholder replaced by its issue.
fn report(template: &str) -> String {
    ISSUES.iter().fold(template.to_string(), |text, (placeholder, issue)| {
        text.replace(placeholder, issue)
    })
}

/// A workspace of its own for one test, emptied when the test starts: a valid node, a faulty node, a device
/// whose name does not match, a file that is no design file and an empty directory.
fn workspace(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join("lint").join(name);
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(path.join("pkg/design")).unwrap();
    std::fs::create_dir_all(path.join("empty")).unwrap();
    std::fs::write(path.join("pkg/design/Probe.node.yaml"), PROBE).unwrap();
    std::fs::write(path.join("pkg/design/Faulty.node.yaml"), FAULTY).unwrap();
    std::fs::write(path.join("pkg/Unit.device.yaml"), UNIT).unwrap();
    std::fs::write(path.join("pkg/notes.yaml"), "a: 1\n").unwrap();
    path
}

fn awsd(directory: &Path, arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_awsd"))
        .args(arguments)
        .current_dir(directory)
        // A root no test file lies below: a source is then written as the path the file was given by.
        .env("AUTOWARE_SYSTEM_DESIGNER_SOURCE_ROOT", "/no-workspace-root")
        .output()
        .unwrap()
}

/// Exit code, stdout and stderr of a run.
fn outcome(output: &Output) -> (Option<i32>, String, String) {
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn usage_error(message: &str) -> (Option<i32>, String, String) {
    (Some(2), String::new(), format!("{USAGE}awsd lint: error: {message}\n"))
}

#[test]
fn a_file_without_issues_succeeds() {
    let workspace = workspace("valid");
    let expected = (Some(0), "Lint succeeded with no errors.\n".to_string(), String::new());
    assert_eq!(
        outcome(&awsd(&workspace, &["lint", "pkg/design/Probe.node.yaml"])),
        expected
    );
    assert_eq!(
        outcome(&awsd(
            &workspace,
            &["lint", "--format", "human", "pkg/design/Probe.node.yaml"]
        )),
        expected
    );
    // The other formats print the issues only, and a file has none.
    assert_eq!(
        outcome(&awsd(
            &workspace,
            &["lint", "pkg/design/Probe.node.yaml", "--format=github-actions"]
        )),
        (Some(0), String::new(), String::new())
    );
    // A warning does not fail the lint: the issues of an experimental file are warnings.
    assert_eq!(
        outcome(&awsd(&workspace, &["lint", "pkg/Unit.device.yaml"])),
        (
            Some(0),
            report("\npkg/Unit.device.yaml:\n  WARNING:2: {UNIT_MISMATCH}\nLint succeeded with no errors.\n"),
            String::new()
        )
    );
}

#[test]
fn a_directory_is_searched_and_its_issues_are_printed_by_file() {
    let workspace = workspace("human");
    let expected = "
pkg/Unit.device.yaml:
  WARNING:2: {UNIT_MISMATCH}

pkg/design/Faulty.node.yaml:
  ERROR:1: {NAME_MISMATCH}
  ERROR: {REQUIRED}
  ERROR: {PASCAL_CASE}
  ERROR: {PACKAGE_NAME}
  WARNING: {NO_VERSION}
";
    assert_eq!(
        outcome(&awsd(&workspace, &["lint", "pkg"])),
        (Some(1), report(expected), String::new())
    );
    // The current directory is searched when no path is given, and a file named twice is linted once.
    assert_eq!(
        outcome(&awsd(&workspace, &["lint"])),
        (Some(1), report(expected), String::new())
    );
    assert_eq!(
        outcome(&awsd(
            &workspace,
            &[
                "lint",
                "pkg/design",
                "./pkg//design/Faulty.node.yaml",
                "pkg/Unit.device.yaml",
                "pkg"
            ]
        )),
        (Some(1), report(expected), String::new())
    );
}

#[test]
fn the_json_report_holds_every_file() {
    let workspace = workspace("json");
    let expected = r#"{
  "files": 3,
  "errors": 4,
  "warnings": 2,
  "results": [
    {
      "file": "pkg/Unit.device.yaml",
      "errors": [],
      "warnings": [
        {
          "message": "{UNIT_MISMATCH}",
          "line": 2,
          "column": 7,
          "yaml_path": "/name"
        }
      ]
    },
    {
      "file": "pkg/design/Faulty.node.yaml",
      "errors": [
        {
          "message": "{NAME_MISMATCH}",
          "line": 1,
          "column": 7,
          "yaml_path": "/name"
        },
        {
          "message": "{REQUIRED}",
          "yaml_path": ""
        },
        {
          "message": "{PASCAL_CASE}"
        },
        {
          "message": "{PACKAGE_NAME}"
        }
      ],
      "warnings": [
        {
          "message": "{NO_VERSION}",
          "yaml_path": "/autoware_system_design_format"
        }
      ]
    },
    {
      "file": "pkg/design/Probe.node.yaml",
      "errors": [],
      "warnings": []
    }
  ]
}
"#;
    assert_eq!(
        outcome(&awsd(&workspace, &["lint", "--format", "json", "pkg"])),
        (Some(1), report(expected), String::new())
    );
}

#[test]
fn the_github_actions_report_is_one_annotation_per_issue() {
    let workspace = workspace("github");
    let expected = "\
::warning file=pkg/Unit.device.yaml,line=2::{UNIT_MISMATCH}
::error file=pkg/design/Faulty.node.yaml,line=1::{NAME_MISMATCH}
::error file=pkg/design/Faulty.node.yaml,line=1::{REQUIRED}
::error file=pkg/design/Faulty.node.yaml,line=1::{PASCAL_CASE}
::error file=pkg/design/Faulty.node.yaml,line=1::{PACKAGE_NAME}
::warning file=pkg/design/Faulty.node.yaml,line=1::{NO_VERSION}
";
    assert_eq!(
        outcome(&awsd(&workspace, &["lint", "--format", "github-actions", "pkg"])),
        (Some(1), report(expected), String::new())
    );
}

#[test]
fn paths_that_name_no_design_file_are_warned_about() {
    let workspace = workspace("no_files");
    assert_eq!(
        outcome(&awsd(&workspace, &["lint", "pkg/notes.yaml", "missing", "empty"])),
        (
            Some(1),
            String::new(),
            "Warning: File does not match entity file pattern: pkg/notes.yaml\n\
             Warning: Path does not exist: missing\n\
             No autoware_system_design_format files found.\n"
                .to_string()
        )
    );
    assert_eq!(
        outcome(&awsd(&workspace, &["lint", "/dev/null", "--format", "json"])),
        (
            Some(1),
            String::new(),
            "Warning: Path is neither file nor directory: /dev/null\n\
             No autoware_system_design_format files found.\n"
                .to_string()
        )
    );
    // The file that is there is linted all the same.
    assert_eq!(
        outcome(&awsd(&workspace, &["lint", "missing", "pkg/design/Probe.node.yaml"])),
        (
            Some(0),
            "Lint succeeded with no errors.\n".to_string(),
            "Warning: Path does not exist: missing\n".to_string()
        )
    );
}

#[test]
fn usage_errors_end_with_code_2() {
    let workspace = workspace("usage");
    assert_eq!(
        outcome(&awsd(&workspace, &["lint", "--format", "xml"])),
        usage_error("argument --format: invalid choice: 'xml' (choose from 'human', 'json', 'github-actions')")
    );
    assert_eq!(
        outcome(&awsd(&workspace, &["lint", "pkg", "--format"])),
        usage_error("argument --format: expected one argument")
    );
    assert_eq!(
        outcome(&awsd(&workspace, &["lint", "--fix", "pkg"])),
        usage_error("unrecognized arguments: --fix")
    );
    // The paths end at the first option after them.
    assert_eq!(
        outcome(&awsd(&workspace, &["lint", "pkg", "--format", "json", "empty"])),
        usage_error("unrecognized arguments: empty")
    );
    // After `--` an argument is a path whatever it looks like.
    assert_eq!(
        outcome(&awsd(&workspace, &["lint", "--", "--format"])),
        (
            Some(1),
            String::new(),
            "Warning: Path does not exist: --format\nNo autoware_system_design_format files found.\n".to_string()
        )
    );
}

#[test]
fn help_is_printed_with_code_0() {
    let workspace = workspace("help");
    let expected = format!(
        "{USAGE}\n\
         Lint autoware_system_design_format YAML files\n\
         \n\
         positional arguments:\n  \
           paths                 File paths or directories to lint (default: current\n                        \
           directory)\n\
         \n\
         options:\n  \
           -h, --help            show this help message and exit\n  \
           --format {{human,json,github-actions}}\n                        \
           Output format (default: human)\n"
    );
    for arguments in [&["lint", "--help"][..], &["lint", "-h"], &["lint", "pkg", "--he"]] {
        assert_eq!(
            outcome(&awsd(&workspace, arguments)),
            (Some(0), expected.clone(), String::new())
        );
    }
    let (code, stdout, stderr) = outcome(&awsd(&workspace, &["lint-workspace", "--help"]));
    assert_eq!((code, stderr.as_str()), (Some(0), ""));
    assert!(stdout.starts_with(
        "usage: awsd lint-workspace [-h] [--paths [PATHS ...]]\n                           \
         [--format {human,json,github-actions}]\n                           [workspace]\n\n\
         Run autoware_system_designer linter for a workspace\n"
    ));
}

#[test]
fn a_workspace_is_linted_by_its_resolved_paths() {
    let workspace = workspace("workspace");
    let root = std::fs::canonicalize(&workspace).unwrap();
    let root = root.to_str().unwrap();
    let unit = format!(
        "::warning file={root}/pkg/Unit.device.yaml,line=2::Entity name 'Other' does not match file name 'Unit'. \
         (source= {root}/pkg/Unit.device.yaml:2:7  yaml_path=/name)\n"
    );
    let faulty = format!(
        "::error file={root}/pkg/design/Faulty.node.yaml,line=1::Entity name 'faulty' does not match file name \
         'Faulty'. (source= {root}/pkg/design/Faulty.node.yaml:1:7  yaml_path=/name)\n"
    );

    // The workspace is the current directory, a directory given, or left for the paths given.
    let (code, stdout, stderr) = outcome(&awsd(&workspace, &["lint-workspace", "--format", "github-actions"]));
    assert_eq!((code, stderr.as_str()), (Some(1), ""));
    assert!(stdout.starts_with(&format!("{unit}{faulty}")), "{stdout}");
    let by_directory = outcome(&awsd(
        &workspace.join("pkg"),
        &["lint-workspace", "..", "--format=github-actions"],
    ));
    assert_eq!(by_directory, (code, stdout, stderr));
    assert_eq!(
        outcome(&awsd(
            &workspace,
            &[
                "lint-workspace",
                "empty",
                "--format",
                "github-actions",
                "--paths",
                "pkg/Unit.device.yaml"
            ]
        )),
        (Some(0), unit, String::new())
    );
    assert_eq!(
        outcome(&awsd(&workspace, &["lint-workspace", "empty"])),
        (
            Some(1),
            String::new(),
            "No autoware_system_design_format files found.\n".to_string()
        )
    );
    assert_eq!(
        outcome(&awsd(&workspace, &["lint-workspace", "missing"])),
        (
            Some(1),
            String::new(),
            format!("Warning: Path does not exist: {root}/missing\nNo autoware_system_design_format files found.\n")
        )
    );
    let (code, stdout, stderr) = outcome(&awsd(&workspace, &["lint-workspace", "pkg", "empty"]));
    assert_eq!((code, stdout.as_str()), (Some(2), ""));
    assert!(stderr.ends_with("awsd lint-workspace: error: unrecognized arguments: empty\n"));
}
