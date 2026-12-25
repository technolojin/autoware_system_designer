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

//! Ranking of the definitions declaring one name.

use awsd_model::model::config::{Config, ConfigCommon, NodeConfig};
use awsd_model::registry::config_registry::{path_distance, EntityGroup, SelectionPolicy, UNRANKED};
use std::rc::Rc;

fn config(file_path: &str, package: Option<&str>) -> Rc<Config> {
    let mut common = ConfigCommon::new("Demo", "Demo.node", "node", awsd_base::Value::Null, file_path);
    common.package = package.map(str::to_string);
    Rc::new(Config::Node(NodeConfig {
        common,
        ..Default::default()
    }))
}

fn policy(anchor_dir: Option<&str>, preferred_package: Option<&str>) -> SelectionPolicy {
    SelectionPolicy {
        anchor_dir: anchor_dir.map(str::to_string),
        preferred_package: preferred_package.map(str::to_string),
    }
}

#[test]
fn test_path_distance_counts_steps_over_common_ancestor() {
    assert_eq!(path_distance("/ws/pkg_a", "/ws/pkg_a/design.yaml"), 1);
    assert_eq!(path_distance("/ws/pkg_a", "/ws/pkg_b/design.yaml"), 3);
    assert_eq!(path_distance("/ws", "/ws"), 0);
}

#[test]
fn test_rank_without_anchor_is_unranked() {
    let policy = policy(None, None);
    assert_eq!(policy.rank(&config("/ws/pkg_a/x.yaml", None)), (1, UNRANKED));
}

#[test]
fn test_rank_prefers_deployment_package_over_proximity() {
    let policy = policy(Some("/ws/pkg_b"), Some("pkg_a"));
    let near = policy.rank(&config("/ws/pkg_b/x.yaml", Some("pkg_b")));
    let far_preferred = policy.rank(&config("/ws/pkg_a/x.yaml", Some("pkg_a")));
    assert!(far_preferred < near);
}

#[test]
fn test_rank_uses_anchor_proximity_within_a_tier() {
    let policy = policy(Some("/ws/pkg_b"), None);
    let near = policy.rank(&config("/ws/pkg_b/x.yaml", None));
    let far = policy.rank(&config("/ws/pkg_a/x.yaml", None));
    assert!(near < far);
}

#[test]
fn test_choose_breaks_ties_by_load_order() {
    let group = EntityGroup::new(
        "Demo.node",
        "Demo",
        "node",
        vec![config("/ws/pkg_a/x.yaml", None), config("/ws/pkg_b/x.yaml", None)],
    );
    let picked = group.choose(&SelectionPolicy::default(), None).unwrap();
    assert_eq!(picked.file_path.to_string_lossy(), "/ws/pkg_a/x.yaml");
}
