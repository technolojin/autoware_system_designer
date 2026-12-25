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

//! Checks on the linked graph: one topic per subscriber, one export per publisher, one path per port.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use awsd_base::Value;
use common::design::{edit_yaml, yaml, ValueExt};
use common::pipeline_harness::{run_pipeline, stage_case, PipelineRun};
use common::TempDir;

const MSG: &str = "sensor_msgs/msg/PointCloud2";
const SYSTEM: &str = "pipeline_pkg/Chain.system.yaml";
const MODULE: &str = "pipeline_pkg/Pipeline.module.yaml";
const FILTER: &str = "pipeline_pkg/Filter.node.yaml";

fn radar() -> Value {
    yaml("{name: radar, entity: Source.node, path: /sensing/radar, compute_unit: main_ecu}")
}

fn radar_to_pipeline() -> Value {
    yaml("[radar.publisher.pointcloud, pipeline.subscriber.pointcloud]")
}

fn global_clock() -> Value {
    yaml(&format!("{{name: clock, message_type: {MSG}, global: /clock}}"))
}

fn edit(workspace: &Path, relative_path: &str, change: impl FnOnce(&mut Value)) {
    edit_yaml(&workspace.join(relative_path), change);
}

fn build(workspace: &Path, tmp: &TempDir) -> PipelineRun {
    run_pipeline(workspace, SYSTEM, tmp.root()).expect("pipeline run")
}

/// The message of the designer error the build fails with, which has to hold the code.
fn fails(workspace: &Path, tmp: &TempDir, code: &str) -> String {
    let failure = run_pipeline(workspace, SYSTEM, tmp.root()).expect_err("the build has to fail");
    assert!(failure.error.is_designer_error(), "{:?}", failure.error);
    let message = failure.error.to_string();
    assert!(message.contains(code), "{message}");
    message
}

/// Topic of the named launch port, by node path.
fn launch_topics(structure: &Value, port_name: &str) -> BTreeMap<String, String> {
    fn walk(data: &Value, port_name: &str, topics: &mut BTreeMap<String, String>) {
        if let Some(ports) = data.get("launcher").and_then(|launcher| launcher.get("ports")) {
            for port in ports.list() {
                if port.at("name").text() == port_name {
                    topics.insert(data.at("path").text().to_string(), port.at("topic").text().to_string());
                }
            }
        }
        for child in data.get("children").map(|children| children.list()).unwrap_or_default() {
            walk(child, port_name, topics);
        }
    }
    let mut topics = BTreeMap::new();
    walk(structure.at("data"), port_name, &mut topics);
    topics
}

#[test]
fn second_publisher_on_another_topic_fails() {
    let tmp = TempDir::new("second_publisher_on_another_topic_fails");
    let workspace = stage_case("module_pipeline", tmp.root());
    edit(&workspace, SYSTEM, |system| {
        system.at_mut("components").push(radar());
        system.at_mut("connections").push(radar_to_pipeline());
    });
    let message = fails(&workspace, &tmp, "E_TOPIC_CONFLICT");
    assert!(message.contains("/sensing/lidar/pointcloud") && message.contains("/sensing/radar/pointcloud"));
}

#[test]
fn publishers_remapped_to_one_topic_share_a_subscriber() {
    let tmp = TempDir::new("publishers_remapped_to_one_topic_share_a_subscriber");
    let workspace = stage_case("module_pipeline", tmp.root());
    edit(&workspace, SYSTEM, |system| {
        system.at_mut("components").push(radar());
        system.at_mut("connections").push(radar_to_pipeline());
        system.set(
            "remaps",
            yaml(
                "- {source: lidar.publisher.pointcloud, topic: /sensing/pointcloud}\n\
                 - {source: radar.publisher.pointcloud, topic: /sensing/pointcloud}\n",
            ),
        );
    });
    let topics = launch_topics(&build(&workspace, &tmp).structure("default"), "pointcloud");
    let values: BTreeSet<&str> = topics.values().map(String::as_str).collect();
    assert_eq!(values, BTreeSet::from(["/sensing/pointcloud"]));
    for path in [
        "/sensing/lidar",
        "/sensing/radar",
        "/perception/pipeline/filter_primary",
    ] {
        assert!(topics.contains_key(path), "{path} in {topics:?}");
    }
}

#[test]
fn wildcard_onto_one_subscriber_fails() {
    let tmp = TempDir::new("wildcard_onto_one_subscriber_fails");
    let workspace = stage_case("module_pipeline", tmp.root());
    edit(&workspace, MODULE, |module| {
        module.set(
            "connections",
            yaml(
                "- [subscriber.pointcloud, 'filter_*.subscriber.pointcloud']\n\
                 - ['filter_*.publisher.objects', node_merger.subscriber.objects1]\n\
                 - [node_merger.publisher.objects, publisher.objects]\n",
            ),
        );
    });
    fails(&workspace, &tmp, "E_TOPIC_CONFLICT");
}

#[test]
fn components_on_one_path_fail() {
    let tmp = TempDir::new("components_on_one_path_fail");
    let workspace = stage_case("module_pipeline", tmp.root());
    edit(&workspace, SYSTEM, |system| {
        let mut component = radar();
        component.set("path", Value::from("/sensing/lidar"));
        system.at_mut("components").push(component);
    });
    let message = fails(&workspace, &tmp, "E_PORT_PATH_DUPLICATE");
    assert!(message.contains("'lidar'") && message.contains("'radar'"));
}

#[test]
fn publisher_exported_twice_fails() {
    let tmp = TempDir::new("publisher_exported_twice_fails");
    let workspace = stage_case("module_pipeline", tmp.root());
    edit(&workspace, MODULE, |module| {
        module.at_mut("publishers").push(yaml("{name: objects_alias}"));
        module
            .at_mut("connections")
            .push(yaml("[node_merger.publisher.objects, publisher.objects_alias]"));
    });
    let message = fails(&workspace, &tmp, "E_EXPORT_TWICE");
    assert!(message.contains("already exported as 'objects'"));
}

#[test]
fn declared_port_without_inner_connection_is_named() {
    let tmp = TempDir::new("declared_port_without_inner_connection_is_named");
    let workspace = stage_case("module_pipeline", tmp.root());
    edit(&workspace, MODULE, |module| {
        module.at_mut("publishers").push(yaml("{name: spare}"));
    });
    edit(&workspace, SYSTEM, |system| {
        system
            .at_mut("connections")
            .push(yaml("[pipeline.publisher.spare, sink.subscriber.objects]"));
    });
    let message = fails(&workspace, &tmp, "E_PORT_UNCONNECTED");
    assert!(message.contains("Pipeline.module.yaml"));
}

#[test]
fn wildcard_skips_global_subscriber() {
    let tmp = TempDir::new("wildcard_skips_global_subscriber");
    let workspace = stage_case("module_pipeline", tmp.root());
    edit(&workspace, FILTER, |node| {
        node.at_mut("subscribers").push(global_clock())
    });
    edit(&workspace, MODULE, |module| {
        module.at_mut("subscribers").push(yaml("{name: clock}"));
    });
    let structure = build(&workspace, &tmp).structure("default");
    let topics = launch_topics(&structure, "clock");
    let values: BTreeSet<&str> = topics.values().map(String::as_str).collect();
    assert_eq!(values, BTreeSet::from(["/clock"]));
    let pipeline = structure.at("data").at("children").named("pipeline");
    assert_eq!(pipeline.at("in_ports").column("name"), vec![Value::from("pointcloud")]);
}

#[test]
fn wildcard_matching_only_global_subscribers_fails() {
    let tmp = TempDir::new("wildcard_matching_only_global_subscribers_fails");
    let workspace = stage_case("module_pipeline", tmp.root());
    edit(&workspace, FILTER, |node| {
        node.at_mut("subscribers").push(global_clock())
    });
    edit(&workspace, MODULE, |module| {
        module.at_mut("subscribers").push(yaml("{name: clock}"));
        module
            .at_mut("connections")
            .push(yaml("[subscriber.clock, 'filter_*.subscriber.clock']"));
    });
    fails(&workspace, &tmp, "E_WILDCARD_PRESET_INPUT");
}
