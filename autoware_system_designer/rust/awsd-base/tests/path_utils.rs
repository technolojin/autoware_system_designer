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

//! The canonical path namespace of manifests and the workspace root token of exported files.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use awsd_base::paths::{
    self, canonical_path, contract_workspace_paths, derive_workspace_root, expand_workspace_paths, is_within,
    owning_package, resolve_manifest_path, WORKSPACE_ROOT_ENV, WORKSPACE_ROOT_TOKEN,
};
use awsd_base::{ospath, vlist, vmap, Value};

/// Held by every test that reads or sets the environment variable of the workspace root.
static ENVIRONMENT: Mutex<()> = Mutex::new(());

fn environment() -> MutexGuard<'static, ()> {
    ENVIRONMENT.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A directory of its own for one test, removed when the test ends.
struct TmpPath(PathBuf);

impl TmpPath {
    fn new(test: &str) -> Self {
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("path_utils-{}-{test}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("temporary directory");
        TmpPath(path)
    }

    fn join(&self, relative: &str) -> PathBuf {
        self.0.join(relative)
    }

    fn text(&self) -> String {
        text(&self.0)
    }
}

impl Drop for TmpPath {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn text(path: &Path) -> String {
    path.to_str().expect("path").to_string()
}

#[test]
fn test_canonical_path_unifies_symlinked_paths() {
    let tmp_path = TmpPath::new("unifies");
    let real_dir = tmp_path.join("real");
    fs::create_dir(&real_dir).unwrap();
    fs::write(real_dir.join("x.yaml"), "").unwrap();
    let link = tmp_path.join("link");
    symlink(&real_dir, &link).unwrap();
    assert_eq!(
        canonical_path(&text(&link.join("x.yaml"))),
        canonical_path(&text(&real_dir.join("x.yaml")))
    );
}

#[test]
fn test_resolve_manifest_path_joins_relative_entries() {
    let tmp_path = TmpPath::new("relative");
    let resolved = resolve_manifest_path(&ospath::join("pkg_a", &["x.yaml"]), &tmp_path.text());
    assert_eq!(resolved, canonical_path(&text(&tmp_path.join("pkg_a/x.yaml"))));
}

#[test]
fn test_resolve_manifest_path_keeps_absolute_entries() {
    let tmp_path = TmpPath::new("absolute");
    let target = text(&tmp_path.join("pkg_a/x.yaml"));
    assert_eq!(resolve_manifest_path(&target, "/elsewhere"), canonical_path(&target));
}

#[test]
fn test_contract_expand_round_trip() {
    let tmp_path = TmpPath::new("round_trip");
    let root = tmp_path.text();
    let payload = vmap! {
        format!("{root}/src/pkg/design/A.node.yaml") => "pkg",
        "cmd" => format!("$(command 'xacro {root}/install/pkg/share/pkg/vehicle.xacro')"),
        "nested" => vlist![vmap! {"path" => format!("{root}/install/pkg/share/pkg/config/a.param.yaml")}],
        "outside" => "/opt/elsewhere/x.yaml",
        "exact" => root.clone(),
    };
    let contracted = contract_workspace_paths(&payload, Some(&root));
    let text = contracted.py_str();
    assert!(!text.contains(&root));
    assert!(text.contains(WORKSPACE_ROOT_TOKEN));
    assert_eq!(contracted.get_str("outside"), Some("/opt/elsewhere/x.yaml"));
    assert_eq!(contracted.get_str("exact"), Some(WORKSPACE_ROOT_TOKEN));
    assert_eq!(expand_workspace_paths(&contracted, Some(&root)), payload);
    assert_eq!(
        expand_workspace_paths(&contracted, Some(&root)).py_repr(),
        payload.py_repr()
    );
}

#[test]
fn test_contract_matches_symlinked_root_spelling() {
    let tmp_path = TmpPath::new("symlinked_root");
    let real_root = tmp_path.join("real");
    fs::create_dir_all(real_root.join("src")).unwrap();
    let link_root = tmp_path.join("link");
    symlink(&real_root, &link_root).unwrap();
    let payload = vmap! {"a" => text(&real_root.join("src/x.yaml"))};
    let contracted = contract_workspace_paths(&payload, Some(&text(&link_root)));
    assert_eq!(
        contracted.get_str("a"),
        Some(format!("{WORKSPACE_ROOT_TOKEN}/src/x.yaml").as_str())
    );
}

#[test]
fn test_derive_workspace_root_matches_relative_tail() {
    let _environment = environment();
    let tmp_path = TmpPath::new("relative_tail");
    let out_root = tmp_path.join("install/pkg/share/pkg");
    fs::create_dir_all(&out_root).unwrap();
    let tokenized = format!("{WORKSPACE_ROOT_TOKEN}/install/pkg/share/pkg");
    assert_eq!(
        derive_workspace_root(&text(&out_root), &tokenized),
        Some(canonical_path(&tmp_path.text()))
    );
}

#[test]
fn test_derive_workspace_root_none_on_mismatch_or_absolute() {
    let _environment = environment();
    let tmp_path = TmpPath::new("mismatch");
    assert_eq!(
        derive_workspace_root(&tmp_path.text(), &format!("{WORKSPACE_ROOT_TOKEN}/other/tail")),
        None
    );
    assert_eq!(
        derive_workspace_root(&tmp_path.text(), "/absolute/never/tokenized"),
        None
    );
}

#[test]
fn test_derive_workspace_root_env_override() {
    let _environment = environment();
    let tmp_path = TmpPath::new("env_override");
    std::env::set_var(WORKSPACE_ROOT_ENV, tmp_path.text());
    let derived = derive_workspace_root("/anywhere", "/absolute");
    std::env::remove_var(WORKSPACE_ROOT_ENV);
    assert_eq!(derived, Some(canonical_path(&tmp_path.text())));
}

#[test]
fn a_tokenized_directory_without_a_tail_is_the_root() {
    let _environment = environment();
    let tmp_path = TmpPath::new("no_tail");
    assert_eq!(
        derive_workspace_root(&tmp_path.text(), WORKSPACE_ROOT_TOKEN),
        Some(canonical_path(&tmp_path.text()))
    );
    assert_eq!(
        derive_workspace_root("/", &format!("{WORKSPACE_ROOT_TOKEN}/")),
        Some("/".to_string())
    );
    // A tail longer than the directory is no match.
    assert_eq!(
        derive_workspace_root("/a", &format!("{WORKSPACE_ROOT_TOKEN}/x/y/z/a")),
        None
    );
}

#[test]
fn payloads_without_a_root_are_kept_and_tokens_are_found() {
    let payload = vmap! {"a" => vlist!["/ws/src", 1i64, Value::Null], "/ws/key" => true};
    assert_eq!(contract_workspace_paths(&payload, None), payload);
    assert_eq!(contract_workspace_paths(&payload, Some("")), payload);
    assert_eq!(expand_workspace_paths(&payload, None), payload);
    assert!(!paths::has_workspace_token(&payload));
    assert!(paths::has_workspace_token(
        &vmap! {"a" => vlist![vmap! {"${workspace_root}/x" => 1i64}]}
    ));
    assert!(paths::has_workspace_token(&Value::from("--path=${workspace_root}")));
}

/// What `os.path.realpath` gives where a link stands before `..`, leads nowhere, or leads to itself.
#[test]
fn links_are_resolved_as_the_file_system_walks_them() {
    let tmp_path = TmpPath::new("links");
    let root = ospath::realpath(&tmp_path.text());
    let at = |relative: &str| ospath::realpath(&format!("{root}/{relative}"));
    fs::create_dir_all(tmp_path.join("real/sub")).unwrap();
    symlink(tmp_path.join("real/sub"), tmp_path.join("link")).unwrap();
    symlink(tmp_path.join("nowhere/x"), tmp_path.join("broken")).unwrap();
    symlink("loop_b", tmp_path.join("loop_a")).unwrap();
    symlink("loop_a", tmp_path.join("loop_b")).unwrap();
    symlink("../real", tmp_path.join("real/sub/up")).unwrap();
    for (path, resolved) in [
        ("link", "real/sub"),
        ("link/", "real/sub"),
        ("real/./sub//", "real/sub"),
        // The parent of a link is the parent of the directory it leads to.
        ("link/../x", "real/x"),
        ("link/up/sub/../y", "real/real/y"),
        ("broken", "nowhere/x"),
        ("broken/z", "nowhere/x/z"),
        ("broken/../z", "nowhere/z"),
        ("loop_a", "loop_a"),
        ("loop_a/x", "loop_a/x"),
        ("missing/../link", "real/sub"),
        ("missing/a/../../link/q", "real/sub/q"),
    ] {
        assert_eq!(at(path), format!("{root}/{resolved}"), "{path}");
    }
    assert!(is_within(&format!("{root}/link/q"), &format!("{root}/real")));
    assert!(!is_within(&format!("{root}/link/../q"), &format!("{root}/real/sub")));
    assert!(is_within(&format!("{root}/real"), &format!("{root}/real/")));
    assert!(!is_within(&format!("{root}/real_other"), &format!("{root}/real")));
}

#[test]
fn the_package_of_a_file_is_the_nearest_one_above_it() {
    let tmp_path = TmpPath::new("owning_package");
    let package = tmp_path.join("ws/src/pkg_a");
    fs::create_dir_all(package.join("design/nodes")).unwrap();
    fs::write(package.join("package.xml"), "<package><name> pkg_a </name></package>").unwrap();
    let file = text(&package.join("design/nodes/A.node.yaml"));
    assert_eq!(
        owning_package(&file),
        Some((Some("pkg_a".to_string()), canonical_path(&text(&package))))
    );
    assert_eq!(owning_package(&text(&tmp_path.join("ws/other/x.yaml"))), None);
}
