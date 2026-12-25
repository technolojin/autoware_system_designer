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

//! Domain bridges: declaration checks, the connections a bridge carries, and its generated process.

mod common;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use awsd_base::common::naming::generate_unique_id;
use awsd_base::log::{Level, Record};
use awsd_base::{vmap, ErrorKind, Value};
use awsd_build::builder::compute_units::{check_communication_domains, default_communication_domain};
use awsd_build::builder::domain_bridges::{bridged_qos, check_domain_bridges, far_side_name, DomainTopology};
use awsd_build::builder::instances::Instance;
use awsd_model::model::config::{BridgeRename, Config, DomainBridge, SystemConfig};
use awsd_model::model::namespace::Namespace;
use awsd_model::parser::data_parser::ConfigParser;
use awsd_schema::{get_semantic_checks, SchemaIssue};
use regex::Regex;

use common::design::{load_yaml, read_text, write_text, yaml, ValueExt};
use common::pipeline_harness::{files_below, run_pipeline, run_pipeline_with, stage_case, PipelineRun, RunOptions};
use common::TempDir;

const BRIDGE_SYSTEM: &str = r#"autoware_system_design_format: 0.5.0

name: Probe.system

communication_domains:
  - name: main
    id: 1
    prefix: /main
  - name: mrm
    id: 3
    prefix: /mrm
  - name: free

compute_units:
  - name: main_ecu
    communication_domain: main
  - name: mrm_ecu
    communication_domain: mrm
  - name: remote_ecu
    kind: offboard
    communication_domain: main

domain_bridges:
  - name: mrm_bridge
    type: ros2_domain_bridge
    compute_unit: main_ecu
    domains: [main, mrm]

components:
  - name: a
    entity: A.node
    compute_unit: main_ecu

connections: []
"#;

fn parse(test: &str) -> SystemConfig {
    parse_text(test, BRIDGE_SYSTEM).expect("system")
}

/// The system a text declares, as the parser reads its file.
fn parse_text(test: &str, text: &str) -> awsd_base::Result<SystemConfig> {
    let tmp = TempDir::new(test);
    let path = tmp.write("Probe.system.yaml", text);
    match ConfigParser::default().parse_entity_file(&path)? {
        Config::System(system) => Ok(system),
        other => panic!("{} is no system", other.full_name),
    }
}

/// The message of the validation error the parser raises on a text.
fn parse_rejected(test: &str, text: &str) -> String {
    let error = parse_text(test, text).expect_err("rejected system");
    assert!(error.is_validation(), "{error:?}");
    error.to_string()
}

/// The issues the semantic checks of a system find in a text, the one on the format version aside.
fn system_issues(text: &str) -> Vec<SchemaIssue> {
    let config = yaml(text);
    let config = config.as_map().expect("mapping");
    let mut issues = Vec::new();
    for check in get_semantic_checks("system") {
        issues.extend(check(config).expect("semantic check"));
    }
    issues.retain(|issue| issue.yaml_path.as_deref() != Some("/autoware_system_design_format"));
    issues
}

fn search(pattern: &str, text: &str) -> bool {
    Regex::new(pattern).expect("pattern of a test").is_match(text)
}

fn bridge(config: &mut SystemConfig) -> &mut DomainBridge {
    config
        .domain_bridges
        .as_mut()
        .and_then(|bridges| bridges.first_mut())
        .expect("bridge")
}

fn rejected(config: &SystemConfig) -> String {
    let error = check_domain_bridges(config).expect_err("rejected bridge");
    assert_eq!(error.kind, ErrorKind::Validation);
    error.to_string()
}

#[test]
fn test_parsed_bridges_pass_the_resolved_check() {
    check_domain_bridges(&parse("parsed")).expect("valid bridges");
}

#[test]
fn test_resolved_check_rejects_a_bridge_that_cannot_run() {
    type Change = fn(&mut DomainBridge);
    let cases: [(Change, &str); 5] = [
        (|bridge| bridge.r#type = "pipe".to_string(), "unsupported type 'pipe'"),
        (
            |bridge| bridge.compute_unit = "lost_ecu".to_string(),
            "undeclared compute unit 'lost_ecu'",
        ),
        (
            |bridge| bridge.compute_unit = "remote_ecu".to_string(),
            "offboard compute unit 'remote_ecu'",
        ),
        (
            |bridge| bridge.domains = vec!["main".to_string(), "ghost".to_string()],
            "undeclared communication domain(s) ['ghost']",
        ),
        (
            |bridge| bridge.domains = vec!["main".to_string(), "free".to_string()],
            "['free'], declared without an identifier",
        ),
    ];
    for (change, message) in cases {
        let mut config = parse("cannot_run");
        change(bridge(&mut config));
        let text = rejected(&config);
        assert!(text.contains("mrm_bridge") && text.contains(message), "{text}");
    }
}

#[test]
fn test_resolved_check_rejects_two_bridges_of_one_domain_pair() {
    let mut config = parse("two_bridges");
    let mut second = bridge(&mut config).clone();
    second.name = "second".to_string();
    second.domains = vec!["mrm".to_string(), "main".to_string()];
    config.domain_bridges.as_mut().expect("bridges").push(second);
    let text = rejected(&config);
    assert!(
        text.contains("'second'") && text.contains("'mrm_bridge' joins already"),
        "{text}"
    );
}

#[test]
fn test_resolved_system_reports_a_domain_without_an_identifier() {
    let mut config = parse("no_identifier");
    config.communication_domains.as_mut().expect("domains")[1].id = None;
    let text = rejected(&config);
    assert!(text.contains("joins ['mrm'], declared without an identifier"), "{text}");
}

#[test]
fn test_bridge_takes_the_weakest_qos_and_the_history_of_the_publishers() {
    let latched_without_depth = || vmap! {"reliability" => "reliable", "durability" => "transient_local"};
    let latched = |depth: i64| vmap! {"reliability" => "reliable", "durability" => "transient_local", "depth" => depth};
    let reliable_latched = || latched(1);
    let cases: Vec<(Vec<Value>, Option<Value>)> = vec![
        (vec![reliable_latched()], Some(reliable_latched())),
        (
            vec![
                reliable_latched(),
                vmap! {"reliability" => "best_effort", "durability" => "volatile", "depth" => 5i64},
            ],
            Some(vmap! {"reliability" => "best_effort", "durability" => "volatile", "depth" => 10i64}),
        ),
        (vec![reliable_latched(); 3], Some(latched(10))),
        (vec![reliable_latched(); 12], Some(latched(12))),
        (vec![reliable_latched(), latched_without_depth()], Some(latched(11))),
        (vec![latched_without_depth()], Some(latched_without_depth())),
        (vec![latched_without_depth(); 12], Some(latched(120))),
        (
            vec![vmap! {"reliability" => "reliable", "durability" => "volatile", "depth" => 1i64}],
            Some(vmap! {"reliability" => "reliable", "durability" => "volatile", "depth" => 10i64}),
        ),
        (vec![reliable_latched(), Value::Null], None),
        (vec![vmap! {"reliability" => "reliable"}], None),
        (
            vec![vmap! {"reliability" => "system_default", "durability" => "volatile"}],
            None,
        ),
        (Vec::new(), None),
    ];
    for (declared, expected) in cases {
        assert_eq!(bridged_qos(&declared).expect("qos"), expected, "{declared:?}");
    }
}

#[test]
fn test_copy_of_a_path_stays_in_its_domain() {
    let path = Namespace::with_domain(["sensing".to_string(), "lidar".to_string()], "mrm");
    assert_eq!(path.clone().domain(), "mrm");
    assert_eq!(Namespace::of(["sensing".to_string(), "lidar".to_string()]).domain(), "");
    // Equal paths of two domains get distinct ids.
    let segments = ["sensing", "lidar"];
    assert_ne!(
        generate_unique_id(&segments, "mrm", &["port", "input"]),
        generate_unique_id(&segments, "main", &["port", "input"])
    );

    let instance = Instance::new("lidar", None, &["sensing"], 0).expect("instance");
    instance.set_communication_domain("mrm");
    instance.set_resolved_path(&["sensing", "lidar_top"]);
    assert_eq!(instance.communication_domain(), "mrm");
    assert_eq!(instance.path(), "/sensing/lidar_top");
}

#[test]
fn test_far_side_name_follows_the_rule_of_the_bridge_type() {
    let mut config = parse("far_side");
    let bridge = bridge(&mut config);
    bridge.domains = vec!["main".to_string(), "sub".to_string()];
    assert_eq!(
        far_side_name(bridge, "/vehicle/status", "/sub", false).expect("topic"),
        "/sub/vehicle/status"
    );
    assert_eq!(
        far_side_name(bridge, "/control/reset", "/sub", true).expect("service"),
        "/to_sub/control/reset"
    );
}

#[test]
fn test_topology_finds_the_bridge_of_two_domains() {
    let topology = DomainTopology::of(&parse("topology"));
    assert_eq!(topology.bridges.len(), 1);
    let name = |bridge: Option<&DomainBridge>| bridge.map(|bridge| bridge.name.clone());
    assert_eq!(
        name(topology.bridge_between(Some("main"), Some("mrm"))).as_deref(),
        Some("mrm_bridge")
    );
    assert_eq!(
        name(topology.bridge_between(Some("mrm"), Some("main"))).as_deref(),
        Some("mrm_bridge")
    );
    assert!(topology.bridge_between(Some("main"), Some("main")).is_none());
    assert!(topology.bridge_between(Some("main"), Some("ghost")).is_none());
    assert_eq!(topology.unit_domains["mrm_ecu"].as_deref(), Some("mrm"));
    assert_eq!(topology.prefixes["mrm"].as_deref(), Some("/mrm"));
}

#[test]
fn test_parser_builds_typed_domain_bridges() {
    let config = parse("typed_bridges");
    let expected = DomainBridge {
        name: "mrm_bridge".to_string(),
        r#type: "ros2_domain_bridge".to_string(),
        compute_unit: "main_ecu".to_string(),
        domains: vec!["main".to_string(), "mrm".to_string()],
        shared_names: Vec::new(),
        renames: Vec::new(),
    };
    assert_eq!(config.domain_bridges, Some(vec![expected]));
    check_domain_bridges(&config).expect("valid bridges");
    assert_eq!(system_issues(BRIDGE_SYSTEM), []);
}

#[test]
fn test_malformed_bridge_is_rejected_by_schema() {
    let cases = [
        ("domains: [main, mrm]", "domains: [main]", "/domain_bridges/0/domains"),
        (
            "domains: [main, mrm]",
            "domains: [main, main]",
            "/domain_bridges/0/domains",
        ),
        (
            "    compute_unit: main_ecu\n    domains",
            "    domains",
            "/domain_bridges/0",
        ),
        ("name: mrm_bridge", "name: MrmBridge", "/domain_bridges/0/name"),
    ];
    for (old, new, path) in cases {
        let message = parse_rejected("malformed_bridge", &BRIDGE_SYSTEM.replace(old, new));
        assert!(message.contains(path), "{message}");
    }
}

#[test]
fn test_undeclared_references_of_a_bridge_are_issues() {
    let text = BRIDGE_SYSTEM
        .replace("domains: [main, mrm]", "domains: [main, ghost]")
        .replace(
            "    compute_unit: main_ecu\n    domains",
            "    compute_unit: lost_ecu\n    domains",
        );
    let issues = system_issues(&text);
    let paths: Vec<Option<&str>> = issues.iter().map(|issue| issue.yaml_path.as_deref()).collect();
    assert_eq!(
        paths,
        [
            Some("/domain_bridges/0/domains"),
            Some("/domain_bridges/0/compute_unit")
        ]
    );
    assert!(issues[0].message.contains("ghost") && issues[1].message.contains("lost_ecu"));
}

const MULTI: &str = "units_pkg/Multi.system.yaml";

fn multi_system(workspace: &Path) -> PathBuf {
    workspace.join("units_pkg").join("Multi.system.yaml")
}

/// Multi with the talker in `main`, the listener in `sub` and the offboard monitor in `far`.
fn stage_multi(tmp_path: &Path, bridge: bool) -> PathBuf {
    let workspace = stage_case("compute_units", tmp_path);
    let system = multi_system(&workspace);
    let bridges = concat!(
        "domain_bridges:\n  - name: sub_bridge\n    type: ros2_domain_bridge\n    compute_unit: main_ecu\n",
        "    domains: [sub, main]\n\n",
    );
    let domains = concat!(
        "communication_domains:\n  - name: main\n    id: 1\n    prefix: /main\n  - name: sub\n    id: 2\n    prefix: /sub\n",
        "  - name: far\n    id: 9\n\n",
    );
    let declared = format!("{domains}{}compute_units:\n", if bridge { bridges } else { "" });
    let text = read_text(&system)
        .replace("compute_units:\n", &declared)
        .replace(
            "  - name: main_ecu\n",
            "  - name: main_ecu\n    communication_domain: main\n",
        )
        .replace(
            "  - name: sub_ecu\n",
            "  - name: sub_ecu\n    communication_domain: sub\n",
        )
        .replace(
            "  - name: remote_ecu\n",
            "  - name: remote_ecu\n    communication_domain: far\n",
        );
    write_text(&system, &text);
    workspace
}

fn stage_multi_with_bridge(tmp_path: &Path) -> PathBuf {
    stage_multi(tmp_path, true)
}

fn build_multi(workspace: &Path, tmp_path: &Path) -> PipelineRun {
    run_pipeline(workspace, MULTI, tmp_path).expect("pipeline run")
}

/// The error of a build of Multi, of any kind.
fn multi_error(workspace: &Path, tmp_path: &Path, strict: bool) -> Box<awsd_base::Error> {
    let options = RunOptions {
        strict,
        ..Default::default()
    };
    let failure = run_pipeline_with(workspace, MULTI, tmp_path, &options).expect_err("the build has to fail");
    failure.error
}

/// What a build writes to the standard error: the lines of its warnings and errors.
fn stderr_lines(records: &[Record]) -> Vec<String> {
    let shown = records.iter().filter(|record| record.level >= Level::Warning);
    shown
        .flat_map(|record| record.message.lines().map(str::to_string))
        .collect()
}

fn lines_with(records: &[Record], text: &str) -> Vec<String> {
    let mut lines = stderr_lines(records);
    lines.retain(|line| line.contains(text));
    lines
}

/// The only item of a list.
fn single(items: &Value) -> &Value {
    let items = items.list();
    assert_eq!(items.len(), 1, "{items:?}");
    &items[0]
}

/// The bridge records of a mode.
fn bridge_records(run: &PipelineRun, mode: &str) -> Value {
    run.structure(mode).at("metadata").at("domain_bridges").clone()
}

/// The only topic the first bridge of the default mode carries.
fn carried_topic(run: &PipelineRun) -> Value {
    single(bridge_records(run, "default").nth(0).at("topics")).clone()
}

fn bridge_config(run: &PipelineRun, mode: &str) -> Value {
    load_yaml(
        &run.exports_dir()
            .join("domain_bridge")
            .join(mode)
            .join("sub_bridge.yaml"),
    )
}

/// The launch files below a directory.
fn launch_files(directory: &Path) -> Vec<PathBuf> {
    let mut files = files_below(directory);
    files.retain(|path| path.to_str().is_some_and(|path| path.ends_with(".launch.xml")));
    files
}

fn child<'a>(structure: &'a Value, name: &str) -> &'a Value {
    structure.at("data").at("children").named(name)
}

fn add_components(workspace: &Path, components: &str, connections: &str) {
    let system = multi_system(workspace);
    let text = read_text(&system).replace("connections:\n", &format!("{components}\nconnections:\n{connections}"));
    write_text(&system, &text);
}

fn declare_bridge_field(workspace: &Path, text: &str) {
    let system = multi_system(workspace);
    let declared = read_text(&system).replace(
        "    domains: [sub, main]\n",
        &format!("    domains: [sub, main]\n{text}"),
    );
    write_text(&system, &declared);
}

#[test]
fn test_bridge_carries_the_connections_between_its_domains() {
    let tmp = TempDir::new("bridge_carries_the_connections_between_its_domains");
    let workspace = stage_multi_with_bridge(tmp.root());
    let run = build_multi(&workspace, tmp.root());

    let structure = run.structure("default");
    let record = single(structure.at("metadata").at("domain_bridges"));
    assert!(record.at("name").text() == "sub_bridge" && record.at("compute_unit").text() == "main_ecu");
    assert_eq!(*record.at("domains"), yaml("[{name: sub, id: 2}, {name: main, id: 1}]"));
    assert_eq!(record.at("node").text(), "/sub_bridge");
    let topic = single(record.at("topics"));
    assert_eq!((topic.at("from").text(), topic.at("to").text()), ("main", "sub"));
    assert_eq!(topic.at("message_type").text(), "std_msgs/msg/String");

    // The first domain of the bridge is the origin of its file; the talker's topic runs the other way.
    let config = bridge_config(&run, "default");
    let topic_name = topic.at("topic").text();
    let far_name = topic.at("far_name").text();
    assert_eq!(
        config,
        vmap! {
            "name" => "sub_bridge",
            "from_domain" => 2i64,
            "to_domain" => 1i64,
            "topics" => vmap! {
                topic_name => vmap! {"type" => "std_msgs/msg/String", "remap" => far_name, "reversed" => true},
            },
        }
    );
    // The listener reads the topic under the prefix of the talker's domain.
    assert_eq!(far_name, format!("/main{topic_name}"));
    let listener = launch_files(&run.launcher_dir("default").join("sub_ecu"));
    let default = format!(r#"default="{far_name}""#);
    assert!(listener.iter().any(|path| read_text(path).contains(&default)));

    // The bridge is a member of its unit, started on its configuration in the installed deployment package.
    let node = child(&structure, "sub_bridge");
    assert!(node.at("compute_unit").text() == "main_ecu" && node.at("package").text() == "domain_bridge");
    let args = "$(find-pkg-share units_pkg)/exports/Multi/domain_bridge/default/sub_bridge.yaml";
    assert_eq!(node.at("launcher").at("args").text(), args);
    let launcher = read_text(
        &run.launcher_dir("default")
            .join("main_ecu")
            .join("sub_bridge")
            .join("sub_bridge.launch.xml"),
    );
    assert!(launcher.contains(r#"exec="domain_bridge" name="sub_bridge""#));
    assert!(launcher.contains(&format!(r#"args="{args}""#)));

    // No bridge joins the domain of the offboard monitor.
    let unbridged = lines_with(&run.records, "no domain bridge joins");
    assert!(!unbridged.is_empty() && unbridged.iter().all(|line| line.contains("'main' -> 'far'")));

    // Without the listener the bridge stays and carries nothing.
    let solo = bridge_records(&run, "solo");
    assert!(single(&solo).at("topics").list().is_empty());
    assert_eq!(*bridge_config(&run, "solo").at("topics"), vmap! {});
}

#[test]
fn test_topic_of_declared_qos_is_bridged_at_startup() {
    let tmp = TempDir::new("topic_of_declared_qos_is_bridged_at_startup");
    let workspace = stage_multi_with_bridge(tmp.root());
    let talker = workspace.join("units_pkg").join("Talker.node.yaml");
    let port = "    message_type: std_msgs/msg/String\n";
    let declared = format!("{port}    qos:\n      reliability: reliable\n      durability: volatile\n");
    write_text(&talker, &read_text(&talker).replace(port, &declared));
    let run = build_multi(&workspace, tmp.root());

    let qos = vmap! {"reliability" => "reliable", "durability" => "volatile"};
    let topic = carried_topic(&run);
    assert_eq!(*topic.at("qos"), qos);
    let config = bridge_config(&run, "default");
    let entry = config.at("topics").at(topic.at("topic").text());
    assert!(matches!(entry.at("wait_for_publisher"), Value::Bool(false)) && *entry.at("qos") == qos);
}

#[test]
fn test_depth_of_a_bridged_publisher_is_a_positive_integer() {
    for depth in ["-1", "0", "true", "'1'"] {
        let tmp = TempDir::new("depth_of_a_bridged_publisher_is_a_positive_integer");
        let workspace = stage_multi_with_bridge(tmp.root());
        let talker = workspace.join("units_pkg").join("Talker.node.yaml");
        let port = "    message_type: std_msgs/msg/String\n";
        let declared = format!("{port}    qos:\n      depth: {depth}\n");
        write_text(&talker, &read_text(&talker).replace(port, &declared));
        let error = multi_error(&workspace, tmp.root(), false);
        assert!(error.is_validation(), "{depth}: {error:?}");
        assert!(
            search("a depth is a positive integer", &error.to_string()),
            "{depth}: {error}"
        );
    }
}

#[test]
fn test_system_without_bridges_exports_none() {
    let tmp = TempDir::new("system_without_bridges_exports_none");
    let workspace = stage_multi(tmp.root(), false);
    let run = build_multi(&workspace, tmp.root());
    assert!(!run.structure("default").at("metadata").has("domain_bridges"));
    let configs = files_below(&run.exports_dir().join("domain_bridge"));
    assert!(!configs
        .iter()
        .any(|path| path.extension().is_some_and(|extension| extension == "yaml")));
    assert!(stderr_lines(&run.records)
        .join("\n")
        .contains("'main' -> 'sub', which no domain bridge joins"));
}

#[test]
fn test_unit_without_a_domain_runs_in_the_default_domain() {
    let tmp = TempDir::new("unit_without_a_domain_runs_in_the_default_domain");
    let workspace = stage_multi_with_bridge(tmp.root());
    let system = multi_system(&workspace);
    let text = read_text(&system).replace(
        "  - name: sub_ecu\n    communication_domain: sub\n",
        "  - name: sub_ecu\n",
    );
    write_text(&system, &text);
    let run = build_multi(&workspace, tmp.root());

    let defaulted = lines_with(&run.records, "declares no communication domain");
    // One warning for the build, whatever the count of modes.
    assert!(
        defaulted.len() == 1 && defaulted[0].contains("'sub_ecu'") && defaulted[0].contains("'main'"),
        "{defaulted:?}"
    );
    let structure = run.structure("default");
    let metadata = structure.at("metadata");
    let unit = metadata.at("compute_units").named("sub_ecu");
    let domain = metadata.at("communication_domains").named("main");
    assert_eq!(unit.at("communication_domain").text(), "main");
    assert_eq!(domain.get("id"), Some(&Value::Int(1)));
    // Talker and listener share the default domain; the bridge carries nothing.
    assert!(metadata.at("domain_bridges").nth(0).at("topics").list().is_empty());
}

#[test]
fn test_default_domain_is_the_one_of_the_lowest_identifier() {
    assert_eq!(
        default_communication_domain(&parse("default_domain")).as_deref(),
        Some("main")
    );
    let moved = parse_text("default_domain", &BRIDGE_SYSTEM.replace("    id: 1\n", "    id: 5\n")).expect("system");
    assert_eq!(default_communication_domain(&moved).as_deref(), Some("mrm"));
}

#[test]
fn test_domains_of_one_prefix_are_rejected() {
    let pattern = r"'main' and 'mrm' share the prefix '/main'";
    let message = parse_rejected(
        "domains_of_one_prefix",
        &BRIDGE_SYSTEM.replace("    prefix: /mrm\n", "    prefix: /main\n"),
    );
    assert!(search(pattern, &message), "{message}");
    let mut config = parse("domains_of_one_prefix");
    config.communication_domains.as_mut().expect("domains")[1].prefix = Some("/main".to_string());
    let error = check_communication_domains(&config).expect_err("rejected domains");
    assert!(error.is_validation(), "{error:?}");
    assert!(search(pattern, &error.to_string()), "{error}");
}

#[test]
fn test_topic_crossing_a_bridge_both_ways_is_rejected() {
    let tmp = TempDir::new("topic_crossing_a_bridge_both_ways_is_rejected");
    let workspace = stage_multi_with_bridge(tmp.root());
    add_components(
        &workspace,
        concat!(
            "  - name: talker_back\n    entity: Talker.node\n    path: /talker\n    compute_unit: sub_ecu\n",
            "  - name: listener_back\n    entity: Listener.node\n    compute_unit: main_ecu\n",
        ),
        "  - - talker_back.publisher.chatter\n    - listener_back.subscriber.chatter\n",
    );
    let message = multi_error(&workspace, tmp.root(), false).to_string();
    let pattern = r"crosses domain bridge 'sub_bridge' from both .* carries a topic one way";
    assert!(search(pattern, &message), "{message}");
}

#[test]
fn test_bridge_echoing_a_topic_back_is_rejected() {
    let tmp = TempDir::new("bridge_echoing_a_topic_back_is_rejected");
    let workspace = stage_multi_with_bridge(tmp.root());
    let plain = build_multi(&workspace, &tmp.root().join("plain"));
    let topic = carried_topic(&plain);

    // A node of `sub` publishes, back to `main`, the name the bridge writes into `sub`.
    let far_name = topic.at("far_name").text();
    let path = far_name.rsplit_once('/').map_or(far_name, |(path, _)| path);
    add_components(
        &workspace,
        &format!(
            concat!(
                "  - name: echo\n    entity: Talker.node\n    path: {}\n    compute_unit: sub_ecu\n",
                "  - name: listener_back\n    entity: Listener.node\n    compute_unit: main_ecu\n",
            ),
            path
        ),
        "  - - echo.publisher.chatter\n    - listener_back.subscriber.chatter\n",
    );
    let message = multi_error(&workspace, &tmp.root().join("echo"), false).to_string();
    let pattern = r"carries '/main.*' out of 'sub' again; a bridge never echoes a topic";
    assert!(search(pattern, &message), "{message}");
}

#[test]
fn test_bridge_writing_two_topics_under_one_name_is_rejected() {
    let tmp = TempDir::new("bridge_writing_two_topics_under_one_name_is_rejected");
    let workspace = stage_multi_with_bridge(tmp.root());
    let plain = build_multi(&workspace, &tmp.root().join("plain"));
    let topic = carried_topic(&plain);

    // A second publisher of `main` renamed to the name the bridge gives the first in `sub`.
    add_components(
        &workspace,
        "  - name: talker_other\n    entity: Talker.node\n    path: /other\n    compute_unit: main_ecu\n",
        "",
    );
    declare_bridge_field(
        &workspace,
        &format!(
            "    renames:\n      - {{from: main, name: /other/chatter, as: {}}}\n",
            topic.at("far_name").text()
        ),
    );
    let message = multi_error(&workspace, &tmp.root().join("twice"), false).to_string();
    let pattern = r"writes both .* into 'sub' as '/main.*'; a name carries one topic";
    assert!(search(pattern, &message), "{message}");
}

#[test]
fn test_subscriber_fed_from_two_domains_is_rejected() {
    let tmp = TempDir::new("subscriber_fed_from_two_domains_is_rejected");
    let workspace = stage_multi_with_bridge(tmp.root());
    add_components(
        &workspace,
        "  - name: talker_twin\n    entity: Talker.node\n    path: /talker\n    compute_unit: sub_ecu\n",
        "  - - talker_twin.publisher.chatter\n    - listener.subscriber.chatter\n",
    );
    let message = multi_error(&workspace, &tmp.root().join("renamed"), false).to_string();
    let pattern = r"E_TOPIC_CONFLICT.* reached under 2 names across communication domains";
    assert!(search(pattern, &message), "{message}");

    // A shared name reaches the subscriber from both domains under the publishers' name.
    let plain_workspace = stage_multi_with_bridge(&tmp.root().join("plain"));
    let plain = build_multi(&plain_workspace, &tmp.root().join("p"));
    let topic = carried_topic(&plain);
    let topic_name = topic.at("topic").text();
    declare_bridge_field(&workspace, &format!("    shared_names: [{topic_name}]\n"));
    let run = build_multi(&workspace, &tmp.root().join("shared"));
    let structure = run.structure("default");
    let listener = child(&structure, "listener");
    assert_eq!(listener.at("in_ports").nth(0).at("topic").text(), topic_name);
}

const SERVICE_NODE: &str = "\
autoware_system_design_format: 0.4.0
name: {name}.node
package:
  name: units_pkg
  provider: dummy
launch:
  plugin: units::{name}
  executable: {executable}
subscribers: []
publishers: []
{kind}:
  - name: reset
    message_type: std_srvs/srv/Trigger
param_files: []
param_values: []
processes: []
";

fn service_node(name: &str, executable: &str, kind: &str) -> String {
    SERVICE_NODE
        .replace("{name}", name)
        .replace("{executable}", executable)
        .replace("{kind}", kind)
}

#[test]
fn test_bridge_carries_a_service_from_the_domain_of_its_server() {
    let tmp = TempDir::new("bridge_carries_a_service_from_the_domain_of_its_server");
    let workspace = stage_multi_with_bridge(tmp.root());
    let package = workspace.join("units_pkg");
    write_text(
        &package.join("Resetter.node.yaml"),
        &service_node("Resetter", "resetter_node", "servers"),
    );
    write_text(
        &package.join("Operator.node.yaml"),
        &service_node("Operator", "operator_node", "clients"),
    );
    let system = package.join("Multi.system.yaml");
    let text = read_text(&system).replace(
        "connections:\n",
        concat!(
            "  - name: resetter\n    entity: Resetter.node\n    compute_unit: sub_ecu\n",
            "  - name: operator\n    entity: Operator.node\n    compute_unit: main_ecu\n\n",
            "connections:\n  - - resetter.server.reset\n    - operator.client.reset\n",
        ),
    );
    write_text(&system, &text);
    let run = build_multi(&workspace, tmp.root());

    let records = bridge_records(&run, "default");
    let record = single(&records);
    let service = single(record.at("services"));
    assert_eq!((service.at("from").text(), service.at("to").text()), ("sub", "main"));
    assert_eq!(service.at("message_type").text(), "std_srvs/srv/Trigger");

    // A service names both domains itself, whichever is the origin of the file.
    let config = bridge_config(&run, "default");
    let service_name = service.at("service").text();
    let far_name = format!("/to_sub{service_name}");
    assert_eq!(
        *config.at("services"),
        vmap! {
            service_name => vmap! {
                "type" => "std_srvs/srv/Trigger",
                "remap" => far_name.as_str(),
                "from_domain" => 2i64,
                "to_domain" => 1i64,
            },
        }
    );
    assert_eq!(service.at("far_name").text(), far_name);
    assert_eq!(config.at("topics").as_map().expect("topics").len(), 1);
    assert!(!stderr_lines(&run.records)
        .join("\n")
        .contains("carries topics and services only"));
}

#[test]
fn test_strict_build_rejects_a_connection_no_bridge_joins() {
    let tmp = TempDir::new("strict_build_rejects_a_connection_no_bridge_joins");
    let workspace = stage_multi_with_bridge(tmp.root());
    let message = multi_error(&workspace, tmp.root(), true).to_string();
    let pattern = r"\[default\] Connection .* 'main' -> 'far', which no domain bridge joins";
    assert!(search(pattern, &message), "{message}");
}

#[test]
fn test_bridge_of_a_domain_emptied_by_a_mode_is_a_defect() {
    let tmp = TempDir::new("bridge_of_a_domain_emptied_by_a_mode_is_a_defect");
    let workspace = stage_multi_with_bridge(tmp.root());
    let run = build_multi(&workspace, tmp.root());
    // The solo mode drops the listener, the only node of the bridged `sub` domain.
    let empty = lines_with(&run.records, "where no node runs");
    assert!(
        empty.len() == 1 && empty[0].contains("'sub_bridge'") && empty[0].contains("'sub'"),
        "{empty:?}"
    );

    let message = multi_error(&workspace, &tmp.root().join("strict"), true).to_string();
    let pattern = r"\[solo\] Domain bridge 'sub_bridge' joins the communication domain 'sub'";
    assert!(search(pattern, &message), "{message}");
}

#[test]
fn test_shared_name_crosses_a_bridge_unchanged() {
    let tmp = TempDir::new("shared_name_crosses_a_bridge_unchanged");
    let workspace = stage_multi_with_bridge(tmp.root());
    let plain = build_multi(&workspace, &tmp.root().join("plain"));
    let topic = carried_topic(&plain);
    let topic_name = topic.at("topic").text();

    declare_bridge_field(&workspace, &format!("    shared_names: [{topic_name}]\n"));
    let run = build_multi(&workspace, &tmp.root().join("shared"));
    let shared = carried_topic(&run);
    assert!(!shared.has("far_name"));
    let config = bridge_config(&run, "default");
    assert_eq!(
        *config.at("topics"),
        vmap! {topic_name => vmap! {"type" => "std_msgs/msg/String", "reversed" => true}}
    );
}

#[test]
fn test_bridged_domain_needs_a_prefix() {
    let pattern = r"joins \['mrm'\], declared without a prefix";
    let message = parse_rejected(
        "bridged_domain_needs_a_prefix",
        &BRIDGE_SYSTEM.replace("    prefix: /mrm\n", ""),
    );
    assert!(search(pattern, &message), "{message}");
    let mut config = parse("bridged_domain_needs_a_prefix");
    config.communication_domains.as_mut().expect("domains")[1].prefix = None;
    let message = rejected(&config);
    assert!(search(pattern, &message), "{message}");
}

#[test]
fn test_design_file_and_resolved_system_report_one_rule_alike() {
    let text = BRIDGE_SYSTEM.replace("    id: 3\n", "");
    let issues = system_issues(&text);
    assert_eq!(issues.len(), 1, "{issues:?}");
    let issue = &issues[0];
    assert_eq!(issue.yaml_path.as_deref(), Some("/domain_bridges/0/domains"));
    assert!(issue.message.contains("joins ['mrm'], declared without an identifier"));
    let mut config = parse("one_rule_alike");
    config.communication_domains.as_mut().expect("domains")[1].id = None;
    let message = rejected(&config);
    assert!(message.contains(&issue.message), "{message}");
}

#[test]
fn test_two_domains_hold_a_node_of_one_path() {
    let tmp = TempDir::new("two_domains_hold_a_node_of_one_path");
    let workspace = stage_multi_with_bridge(tmp.root());
    let system = multi_system(&workspace);
    let text = read_text(&system);
    let start = text.find("  - name: talker\n").expect("talker component");
    let component = text[start..].split("\n  - name:").next().expect("component");
    let mut twin = component
        .replace("  - name: talker\n", "  - name: talker_twin\n")
        .replace("main_ecu", "sub_ecu");
    if !twin.contains("path:") {
        twin.push_str("\n    path: /talker");
    }
    let doubled = format!("{component}\n{}", twin.trim_end_matches('\n'));
    write_text(&system, &text.replace(component, &doubled));
    let run = build_multi(&workspace, tmp.root());

    let structure = run.structure("default");
    let children = structure.at("data").at("children").list().iter();
    let twins: Vec<&Value> = children.filter(|child| child.at("path").text() == "/talker").collect();
    let mut units: Vec<&str> = twins.iter().map(|child| child.at("compute_unit").text()).collect();
    units.sort_unstable();
    assert_eq!(units, ["main_ecu", "sub_ecu"]);
    let out_ports = twins.iter().flat_map(|child| child.at("out_ports").list());
    let ports: Vec<&str> = out_ports.map(|port| port.at("unique_id").text()).collect();
    let distinct: BTreeSet<&str> = ports.iter().copied().collect();
    assert_eq!(ports.len(), distinct.len());
}

#[test]
fn test_renamed_topic_takes_its_declared_name() {
    let tmp = TempDir::new("renamed_topic_takes_its_declared_name");
    let workspace = stage_multi_with_bridge(tmp.root());
    let plain = build_multi(&workspace, &tmp.root().join("plain"));
    let topic = carried_topic(&plain);
    let topic_name = topic.at("topic").text();

    declare_bridge_field(
        &workspace,
        &format!("    renames:\n      - {{from: main, name: {topic_name}, as: /custom/talk}}\n"),
    );
    let run = build_multi(&workspace, &tmp.root().join("renamed"));
    let renamed = carried_topic(&run);
    assert_eq!(renamed.at("far_name").text(), "/custom/talk");
    let config = bridge_config(&run, "default");
    assert_eq!(config.at("topics").at(topic_name).at("remap").text(), "/custom/talk");
    let listener = launch_files(&run.launcher_dir("default").join("sub_ecu"));
    assert!(listener
        .iter()
        .any(|path| read_text(path).contains(r#"default="/custom/talk""#)));
}

#[test]
fn test_rename_without_a_connection_carries_the_publisher_topic() {
    let tmp = TempDir::new("rename_without_a_connection_carries_the_publisher_topic");
    let workspace = stage_multi_with_bridge(tmp.root());
    let plain = build_multi(&workspace, &tmp.root().join("plain"));
    let topic = carried_topic(&plain);
    let topic_name = topic.at("topic").text();

    // In solo the talker has no subscriber; the declared rename still crosses the bridge.
    declare_bridge_field(
        &workspace,
        &format!(
            concat!(
                "    renames:\n      - {{from: main, name: {}, as: /custom/talk}}\n",
                "      - {{from: sub, name: /nobody, as: /custom/nobody}}\n",
            ),
            topic_name
        ),
    );
    let run = build_multi(&workspace, &tmp.root().join("renamed"));
    let records = bridge_records(&run, "solo");
    let solo = single(records.nth(0).at("topics"));
    assert_eq!(
        *solo,
        vmap! {
            "topic" => topic_name,
            "message_type" => "std_msgs/msg/String",
            "from" => "main",
            "to" => "sub",
            "far_name" => "/custom/talk",
        }
    );
    let dead = lines_with(&run.records, "where no node publishes or serves it");
    assert!(
        !dead.is_empty() && dead.iter().all(|line| line.contains("'/nobody' from 'sub'")),
        "{dead:?}"
    );
}

#[test]
fn test_resolved_check_rejects_a_contradicting_rename() {
    let cases = [
        (
            "[{from: free, name: /a, as: /b}]",
            "renames '/a' from 'free', which it does not join",
        ),
        (
            "[{from: main, name: /a, as: /b}, {from: main, name: /a, as: /b}]",
            "renames '/a' from 'main' twice",
        ),
        (
            "[{from: main, name: /shared, as: /b}]",
            "renames '/shared', which it also shares",
        ),
    ];
    for (renames, message) in cases {
        let text = BRIDGE_SYSTEM.replace(
            "    domains: [main, mrm]\n",
            &format!("    domains: [main, mrm]\n    shared_names: [/shared]\n    renames: {renames}\n"),
        );
        let found = parse_rejected("contradicting_rename", &text);
        assert!(search(message, &found), "{found}");

        let mut config = parse("contradicting_rename");
        let declared = yaml(renames);
        let renames = declared.list().iter().map(BridgeRename::from_dict);
        let renames: Vec<BridgeRename> = renames.map(|rename| rename.expect("rename")).collect();
        let bridge = bridge(&mut config);
        bridge.shared_names = vec!["/shared".to_string()];
        bridge.renames = renames;
        let found = rejected(&config);
        assert!(search(message, &found), "{found}");
    }
}

#[test]
fn test_module_input_names_the_topic_in_its_domain() {
    let tmp = TempDir::new("module_input_names_the_topic_in_its_domain");
    let workspace = stage_multi_with_bridge(tmp.root());
    write_text(
        &workspace.join("units_pkg").join("ListenerBox.module.yaml"),
        concat!(
            "autoware_system_design_format: 0.5.0\n\nname: ListenerBox.module\n\n",
            "instances:\n  - name: listener\n    entity: Listener.node\n\n",
            "subscribers:\n  - name: chatter\n\npublishers: []\n\n",
            "connections:\n  - - subscriber.chatter\n    - listener.subscriber.chatter\n",
        ),
    );
    let system = multi_system(&workspace);
    let text = read_text(&system).replace(
        "  - name: listener\n    entity: Listener.node\n",
        "  - name: listener\n    entity: ListenerBox.module\n",
    );
    write_text(&system, &text);
    let run = build_multi(&workspace, tmp.root());
    let structure = run.structure("default");
    let topic = carried_topic(&run);
    let far_name = topic.at("far_name").text();
    let listener_box = child(&structure, "listener");
    assert_eq!(listener_box.at("communication_domain").text(), "sub");
    assert_eq!(listener_box.at("in_ports").nth(0).at("topic").text(), far_name);
    assert_eq!(far_name, format!("/main{}", topic.at("topic").text()));
    let node = listener_box.at("children").nth(0);
    assert_eq!(node.at("in_ports").nth(0).at("topic").text(), far_name);
}
