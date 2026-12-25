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

//! Optional smoke test over an external design package (e.g. autoware_sample_designs).
//!
//! It runs only when `AWSD_EXTERNAL_DESIGNS_DIR` points at a package directory and
//! `AWSD_EXTERNAL_DESIGNS_TARGET` names a deployment target inside it. The test suite of the repository passes
//! without this; it exists to catch drift against real-world designs living outside this repository.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn awsd(arguments: &[&Path]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_awsd"))
        .args(arguments)
        .output()
        .unwrap()
}

fn printed(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr)
}

/// True when a file `system_structure/<mode>.json` is below a directory.
fn holds_a_structure(directory: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return false;
    };
    entries.flatten().map(|entry| entry.path()).any(|path| {
        if path.is_dir() {
            return holds_a_structure(&path);
        }
        let in_structure_dir = path.parent().and_then(Path::file_name) == Some("system_structure".as_ref());
        in_structure_dir && path.extension() == Some("json".as_ref())
    })
}

#[test]
fn test_external_design_package_builds() {
    let (Some(external), Some(target)) = (
        std::env::var_os("AWSD_EXTERNAL_DESIGNS_DIR").filter(|value| !value.is_empty()),
        std::env::var_os("AWSD_EXTERNAL_DESIGNS_TARGET").filter(|value| !value.is_empty()),
    ) else {
        eprintln!("skipped: set AWSD_EXTERNAL_DESIGNS_DIR and AWSD_EXTERNAL_DESIGNS_TARGET to run");
        return;
    };
    let external = PathBuf::from(external);
    assert!(
        external.is_dir(),
        "AWSD_EXTERNAL_DESIGNS_DIR is not a directory: {}",
        external.display()
    );
    let tmp_path = Path::new(env!("CARGO_TARGET_TMPDIR")).join("external_designs");
    let _ = std::fs::remove_dir_all(&tmp_path);
    std::fs::create_dir_all(&tmp_path).unwrap();

    // The manifests of the external package come from the collector, so package attribution matches a
    // workspace build.
    let manifest_dir = tmp_path.join("manifests");
    let collected = awsd(&[
        "collect".as_ref(),
        &external,
        &manifest_dir,
        &tmp_path.join("install"),
        "--package-map-mode".as_ref(),
        "source".as_ref(),
    ]);
    assert!(collected.status.success(), "{}", printed(&collected));

    let out_root = tmp_path.join("out");
    let deployment = external.join(target);
    let workspace_yaml = external.join("workspace.yaml");
    let mut arguments: Vec<&Path> = vec!["deploy".as_ref(), &deployment, &manifest_dir, &out_root];
    if workspace_yaml.is_file() {
        arguments.push(&workspace_yaml);
    }
    let built = awsd(&arguments);
    assert!(built.status.success(), "{}", printed(&built));
    assert!(holds_a_structure(&out_root.join("exports")));
}
