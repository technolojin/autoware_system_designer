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

//! The definitions declaring one name: the pick is memoized by the first use, not by a look.

use std::rc::Rc;

use awsd_model::model::config::{Config, ConfigCommon, NodeConfig};
use awsd_model::registry::config_registry::{format_duplicate_report, EntityGroup, SelectionPolicy};

fn config(file_path: &str, package: &str) -> Rc<Config> {
    let mut common = ConfigCommon::new("Demo", "Demo.node", "node", awsd_base::Value::Null, file_path);
    common.package = Some(package.to_string());
    Rc::new(Config::Node(NodeConfig {
        common,
        ..Default::default()
    }))
}

fn group() -> Rc<EntityGroup> {
    Rc::new(EntityGroup::new(
        "Demo.node",
        "Demo",
        "node",
        vec![config("/ws/pkg_a/x.yaml", "pkg_a"), config("/ws/pkg_b/x.yaml", "pkg_b")],
    ))
}

fn anchored(anchor_dir: &str) -> SelectionPolicy {
    SelectionPolicy {
        anchor_dir: Some(anchor_dir.to_string()),
        preferred_package: None,
    }
}

#[test]
fn test_choose_does_not_memoize_or_mark_used() {
    let group = group();
    group.choose(&SelectionPolicy::default(), None).unwrap();
    assert!(!group.used());
    assert!(group.selected().is_none());
    let picked = group.choose(&anchored("/ws/pkg_b"), None).unwrap();
    assert_eq!(picked.file_path.to_string_lossy(), "/ws/pkg_b/x.yaml");
}

#[test]
fn test_resolve_memoizes_and_flags_first_use_once() {
    let group = group();
    let (first, first_use) = group.resolve(&SelectionPolicy::default(), None).unwrap();
    assert!(first_use && group.used());
    let (again, first_use) = group.resolve(&anchored("/ws/pkg_b"), None).unwrap();
    assert!(!first_use);
    assert!(Rc::ptr_eq(&again, &first));
    assert!(Rc::ptr_eq(&group.choose(&anchored("/ws/pkg_b"), None).unwrap(), &first));
}

#[test]
fn test_describe_marks_only_the_memoized_selection() {
    let group = group();
    assert!(!group.describe().contains("->"));
    group.resolve(&SelectionPolicy::default(), None).unwrap();
    let report = format_duplicate_report(&[Rc::clone(&group)]);
    let marked: Vec<&str> = report
        .lines()
        .filter(|line| line.trim_start().starts_with("->"))
        .collect();
    assert_eq!(marked.len(), 1);
    assert!(marked[0].contains("pkg_a"));
    assert_eq!(
        report,
        "Duplicate entity 'Demo.node':\n  -> /ws/pkg_a/x.yaml  [pkg_a]\n     /ws/pkg_b/x.yaml  [pkg_b]"
    );
}
