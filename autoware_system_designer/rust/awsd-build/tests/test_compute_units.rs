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

//! Compute unit and communication domain rules on a resolved system.

mod common;

use std::path::{Path, PathBuf};

use awsd_base::log::capture;
use awsd_base::{vmap, ErrorKind, Value};
use awsd_build::builder::compute_units::{
    apply_default_communication_domain, check_communication_domains, check_component_compute_units,
    communication_domain_records, compute_unit_names, compute_unit_records, default_communication_domain,
    deployment_compute_unit_records, warn_default_communication_domains,
};
use awsd_export::artifacts::{load_build_artifacts, BuildArtifacts};
use awsd_model::model::config::{Component, ComputeUnit, Config, SystemConfig};
use awsd_model::parser::data_parser::ConfigParser;
use awsd_schema::yaml_schema::get_semantic_checks;
use awsd_schema::SchemaIssue;

use common::design::{read_text, replace_in_file, write_text, yaml, ValueExt};
use common::pipeline_harness::{files_below, run_pipeline, stage_case, PipelineRun};
use common::{warnings, TempDir};

const SYSTEM_HEAD: &str = r#"autoware_system_design_format: 0.5.0

name: Probe.system

modes:
  - name: default
    default: true
  - name: sim

compute_units:
  - name: main_ecu
  - name: sub_ecu
    kind: offboard

components:
  - name: a
    entity: A.node
    compute_unit: main_ecu

connections: []
"#;

const DOMAIN_SYSTEM: &str = r#"autoware_system_design_format: 0.5.0

name: Probe.system

communication_domains:
  - name: main
    id: 1
  - name: mrm
    id: 3
  - name: free

compute_units:
  - name: main_ecu
    communication_domain: main

components:
  - name: a
    entity: A.node
    compute_unit: main_ecu

connections: []
"#;

fn parse(tmp: &TempDir, content: &str) -> SystemConfig {
    let path = tmp.write("Probe.system.yaml", content);
    match ConfigParser::default().parse_entity_file(&path).expect("system") {
        Config::System(config) => config,
        other => panic!("not a system: {}", other.entity_type),
    }
}

fn unit(name: &str, communication_domain: Option<&str>) -> ComputeUnit {
    let mut entry = vmap! {"name" => name};
    if let (Some(domain), Some(fields)) = (communication_domain, entry.as_map_mut()) {
        fields.insert("communication_domain", domain);
    }
    ComputeUnit::from_dict(&entry).expect("unit")
}

#[test]
fn test_resolved_check_rejects_invalid_unit_name() {
    let tmp = TempDir::new("invalid_unit_name");
    let mut config = parse(&tmp, SYSTEM_HEAD);
    config
        .compute_units
        .as_mut()
        .expect("units")
        .push(unit("Sim-ECU", None));
    let error = check_component_compute_units(&config).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Validation);
    assert!(error
        .message
        .starts_with("Invalid compute unit name 'Sim-ECU'; expected ^[a-z][a-z0-9_]*$ (source= "));
    assert!(
        error.message.ends_with("yaml_path=/compute_units/2/name)"),
        "{}",
        error.message
    );
}

#[test]
fn test_resolved_check_names_component_and_unit() {
    let tmp = TempDir::new("component_and_unit");
    let mut config = parse(&tmp, SYSTEM_HEAD);
    check_component_compute_units(&config).expect("bound components");
    let late = Component::from_dict(&vmap! {"name" => "late", "entity" => "L.node", "compute_unit" => "ghost_ecu"})
        .expect("component");
    config.components.as_mut().expect("components").push(late);
    let error = check_component_compute_units(&config).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Validation);
    assert!(error.message.contains("late"), "{}", error.message);
    assert!(error.message.contains("ghost_ecu"), "{}", error.message);
}

#[test]
fn test_parsed_communication_domains_pass_the_resolved_check() {
    let tmp = TempDir::new("domains_pass");
    let config = parse(&tmp, DOMAIN_SYSTEM);
    check_communication_domains(&config).expect("declared domains");
}

#[test]
fn test_resolved_check_rejects_shared_identifiers_and_undeclared_domains() {
    let tmp = TempDir::new("shared_identifiers");
    let mut config = parse(&tmp, DOMAIN_SYSTEM);
    config
        .compute_units
        .as_mut()
        .expect("units")
        .push(unit("late_ecu", Some("ghost")));
    let error = check_communication_domains(&config).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Validation);
    assert!(
        error.message.contains("late_ecu") && error.message.contains("ghost"),
        "{}",
        error.message
    );

    let mut config = parse(&tmp, DOMAIN_SYSTEM);
    config.communication_domains.as_mut().expect("domains")[1].id = Some(1);
    let error = check_communication_domains(&config).unwrap_err();
    assert!(error.message.contains("'main' and 'mrm'"), "{}", error.message);
}

#[test]
fn a_system_without_units_passes_the_component_check() {
    let config = SystemConfig::default();
    check_component_compute_units(&config).expect("no units");
    assert!(compute_unit_names(&config).is_empty());
    assert!(compute_unit_records(&config, true).is_empty());
    assert!(communication_domain_records(&config).is_empty());
    assert_eq!(default_communication_domain(&config), None);
}

#[test]
fn units_without_a_domain_run_in_the_default_one() {
    let tmp = TempDir::new("default_domain");
    let mut config = parse(&tmp, DOMAIN_SYSTEM);
    config
        .compute_units
        .as_mut()
        .expect("units")
        .push(unit("sub_ecu", None));
    assert_eq!(default_communication_domain(&config).as_deref(), Some("main"));

    let records = compute_unit_records(&config, true);
    assert_eq!(
        records[1].py_repr(),
        "{'name': 'sub_ecu', 'kind': 'onboard', 'description': '', 'requires': [], 'communication_domain': 'main', \
         'domain_id': 1}"
    );
    let plain = compute_unit_records(&config, false);
    assert_eq!(plain[1].get("domain_id"), None);
    assert_eq!(
        deployment_compute_unit_records([&config, &config]).len(),
        2,
        "a unit of several modes is listed once"
    );
    assert_eq!(
        communication_domain_records(&config)[2].py_repr(),
        "{'name': 'free', 'description': ''}"
    );

    let (defaulted, records) = capture(|| {
        let defaulted = apply_default_communication_domain(&mut config);
        warn_default_communication_domains(&defaulted);
        defaulted
    });
    assert_eq!(defaulted.get("sub_ecu").map(String::as_str), Some("main"));
    assert_eq!(defaulted.len(), 1);
    assert_eq!(
        config.compute_units.as_ref().expect("units")[1]
            .communication_domain
            .as_deref(),
        Some("main")
    );
    assert_eq!(
        warnings(&records),
        ["Compute unit 'sub_ecu' declares no communication domain; it runs in the default communication domain 'main'"]
    );
}

/// Head of the systems the declaration tests complete with their components.
const DECLARATION_HEAD: &str = "\
autoware_system_design_format: 0.5.0

name: Probe.system

modes:
  - name: default
    default: true
  - name: sim

compute_units:
  - name: main_ecu
  - name: sub_ecu
    kind: offboard
";

/// The issues the semantic checks of a system find in a design, the one of the format version aside.
fn system_issues(text: &str) -> Vec<SchemaIssue> {
    let config = yaml(text);
    let config = config.as_map().expect("system design");
    let mut issues = Vec::new();
    for check in get_semantic_checks("system") {
        issues.extend(check(config).expect("semantic check"));
    }
    issues.retain(|issue| issue.yaml_path.as_deref() != Some("/autoware_system_design_format"));
    issues
}

fn issue_paths(issues: &[SchemaIssue]) -> Vec<Option<&str>> {
    issues.iter().map(|issue| issue.yaml_path.as_deref()).collect()
}

#[test]
fn test_declaration_accepts_bound_components() {
    let text = format!(
        "{DECLARATION_HEAD}
components:
  - name: a
    entity: A.node
    compute_unit: main_ecu
  - name: b
    entity: B.node
    compute_unit: sub_ecu

connections: []

sim:
  override:
    components:
      - name: b
        entity: BSim.node
        compute_unit: sub_ecu
"
    );
    assert_eq!(system_issues(&text), []);
}

#[test]
fn test_declaration_rejects_undeclared_unit_in_mode_override() {
    let text = format!(
        "{DECLARATION_HEAD}
components:
  - name: a
    entity: A.node
    compute_unit: main_ecu

connections: []

sim:
  override:
    components:
      - name: a
        entity: ASim.node
        compute_unit: ghost_ecu
"
    );
    let issues = system_issues(&text);
    assert_eq!(issues.len(), 1);
    assert_eq!(
        issues[0].yaml_path.as_deref(),
        Some("/sim/override/components/0/compute_unit")
    );
    assert!(issues[0].message.contains("ghost_ecu"));
}

#[test]
fn test_declaration_rejects_component_without_unit() {
    let text = format!(
        "{DECLARATION_HEAD}
components:
  - name: a
    entity: A.node

connections: []
"
    );
    let issues = system_issues(&text);
    assert_eq!(issue_paths(&issues), [Some("/components/0/compute_unit")]);
    assert!(issues[0].message.contains("has no compute_unit"));
}

#[test]
fn test_declaration_rejects_duplicate_unit_names() {
    let text = "\
autoware_system_design_format: 0.5.0

name: Probe.system

compute_units:
  - name: main_ecu
  - name: main_ecu

components:
  - name: a
    entity: A.node
    compute_unit: main_ecu

connections: []
";
    let issues = system_issues(text);
    assert_eq!(issue_paths(&issues), [Some("/compute_units/1/name")]);
}

/// Designs that only tag components keep working: nothing to check against.
#[test]
fn test_undeclared_system_keeps_free_form_units() {
    let text = "\
autoware_system_design_format: 0.4.0

name: Probe.system

components:
  - name: a
    entity: A.node
    compute_unit: anything

connections: []
";
    assert_eq!(system_issues(text), []);
}

#[test]
fn test_variant_root_declaration_is_forbidden() {
    let text = "\
autoware_system_design_format: 0.5.0

name: Probe.system

base: Other.system

compute_units:
  - name: main_ecu
";
    let issues = system_issues(text);
    assert!(issues
        .iter()
        .any(|issue| issue.yaml_path.as_deref() == Some("/compute_units")));
}

#[test]
fn test_undeclared_domain_of_a_unit_is_an_issue() {
    let text = DOMAIN_SYSTEM.replace("communication_domain: main", "communication_domain: ghost");
    let issues = system_issues(&text);
    assert_eq!(issue_paths(&issues), [Some("/compute_units/0/communication_domain")]);
    assert!(issues[0].message.contains("ghost"));
}

const MULTI: &str = "units_pkg/Multi.system.yaml";

fn artifacts_of(run: &PipelineRun) -> BuildArtifacts {
    load_build_artifacts(run.out_root.to_str().expect("path"), &run.system_name).expect("artifacts of the build")
}

fn names(units: &[Value]) -> Vec<&str> {
    units.iter().map(|unit| unit.at("name").text()).collect()
}

fn unit_launcher(run: &PipelineRun, mode: &str, unit: &str) -> PathBuf {
    run.launcher_dir(mode).join(unit).join(format!("{unit}.launch.xml"))
}

#[test]
fn test_export_carries_declaration_and_launches_every_declared_unit() {
    let tmp = TempDir::new("export_carries_declaration_and_launches_every_declared_unit");
    let workspace = stage_case("compute_units", tmp.root());
    let run = run_pipeline(&workspace, MULTI, tmp.root()).expect("pipeline run");

    let artifacts = artifacts_of(&run);
    assert_eq!(names(&artifacts.compute_units), ["main_ecu", "sub_ecu", "remote_ecu"]);
    let kinds: Vec<&str> = artifacts
        .compute_units
        .iter()
        .map(|unit| unit.at("kind").text())
        .collect();
    assert_eq!(kinds, ["onboard", "onboard", "offboard"]);

    for mode in ["default", "solo"] {
        let structure = run.structure(mode);
        assert_eq!(
            names(structure.at("metadata").at("compute_units").list()),
            ["main_ecu", "sub_ecu", "remote_ecu"]
        );
        for unit in ["main_ecu", "sub_ecu"] {
            assert!(unit_launcher(&run, mode, unit).is_file());
        }
        // The offboard unit's component is designed but never launched by the export.
        assert!(names(structure.at("data").at("children").list()).contains(&"monitor"));
        assert!(!run.launcher_dir(mode).join("remote_ecu").exists());
        let of_monitor = |path: &PathBuf| {
            let name = path.file_name().and_then(|name| name.to_str()).expect("file name");
            name.starts_with("monitor") && name.ends_with(".launch.xml")
        };
        assert!(!files_below(&run.launcher_dir(mode)).iter().any(of_monitor));
    }

    // solo mode removes the only sub_ecu component; the unit still has an (empty) launcher.
    let solo_sub = read_text(&unit_launcher(&run, "solo", "sub_ecu"));
    assert!(!solo_sub.contains("<include"));
}

#[test]
fn test_manifest_lists_the_units_of_every_mode() {
    let tmp = TempDir::new("manifest_lists_the_units_of_every_mode");
    let workspace = stage_case("compute_units", tmp.root());
    let system = workspace.join(MULTI);
    let extended = read_text(&system)
        + "    compute_units:
      - name: sub_ecu
  override:
    compute_units:
      - name: main_ecu
        description: Solo unit.
      - name: spare_ecu
        kind: offboard
";
    write_text(&system, &extended);
    let run = run_pipeline(&workspace, MULTI, tmp.root()).expect("pipeline run");

    let artifacts = artifacts_of(&run);
    // A unit is recorded as the default mode declares it; a unit of another mode alone follows.
    let units: Vec<(&str, &str)> = artifacts
        .compute_units
        .iter()
        .map(|unit| (unit.at("name").text(), unit.at("kind").text()))
        .collect();
    assert_eq!(
        units,
        [
            ("main_ecu", "onboard"),
            ("sub_ecu", "onboard"),
            ("remote_ecu", "offboard"),
            ("spare_ecu", "offboard"),
        ]
    );
    assert_eq!(
        artifacts.compute_units[0].at("description").text(),
        "Primary unit hosting the talker."
    );
    let launch_units: Vec<(&str, Vec<&str>)> = artifacts
        .launch_units
        .iter()
        .map(|(mode, units)| (mode.as_str(), units.iter().map(String::as_str).collect()))
        .collect();
    assert_eq!(
        launch_units,
        [("default", vec!["main_ecu", "sub_ecu"]), ("solo", vec!["main_ecu"])]
    );
    let solo = run.structure("solo");
    assert_eq!(
        names(solo.at("metadata").at("compute_units").list()),
        ["main_ecu", "remote_ecu", "spare_ecu"]
    );
}

#[test]
fn test_export_carries_the_reference_latency_and_no_visualization() {
    let tmp = TempDir::new("export_carries_the_reference_latency_and_no_visualization");
    let workspace = stage_case("compute_units", tmp.root());
    let latency_dir = workspace.join("units_pkg").join("latency");
    write_text(
        &latency_dir.join("default_latency.json"),
        r#"{"schema": "autoware_system_designer/latency/2"}"#,
    );
    write_text(&latency_dir.join("unknown_latency.json"), "{}");
    let run = run_pipeline(&workspace, MULTI, tmp.root()).expect("pipeline run");

    let exported = run.exports_dir().join("latency");
    let mut exported_names: Vec<String> = std::fs::read_dir(&exported)
        .expect("exported latency directory")
        .map(|entry| entry.expect("entry").file_name().to_str().expect("name").to_string())
        .collect();
    exported_names.sort();
    assert_eq!(exported_names, ["default_latency.json"]);
    assert_eq!(
        read_text(&exported.join("default_latency.json")),
        read_text(&latency_dir.join("default_latency.json"))
    );
    assert!(!run.exports_dir().join("visualization").exists());
}

/// The compute unit case with a domain of the given identifier for `sub_ecu` and one without for `remote_ecu`.
fn stage_multi_with_domains(tmp: &TempDir, sub_id: i64) -> PathBuf {
    let workspace = stage_case("compute_units", tmp.root());
    let system: &Path = &workspace.join(MULTI);
    replace_in_file(
        system,
        "compute_units:\n",
        &format!("communication_domains:\n  - name: sub\n    id: {sub_id}\n  - name: free\n\ncompute_units:\n"),
    );
    replace_in_file(
        system,
        "  - name: sub_ecu\n",
        "  - name: sub_ecu\n    communication_domain: sub\n",
    );
    replace_in_file(
        system,
        "  - name: remote_ecu\n",
        "  - name: remote_ecu\n    communication_domain: free\n",
    );
    workspace
}

#[test]
fn test_unit_launcher_sets_the_identifier_of_the_unit_domain() {
    let tmp = TempDir::new("unit_launcher_sets_the_identifier_of_the_unit_domain");
    let workspace = stage_multi_with_domains(&tmp, 2);
    let run = run_pipeline(&workspace, MULTI, tmp.root()).expect("pipeline run");

    let artifacts = artifacts_of(&run);
    // A unit declaring no domain takes the default one; a domain without an identifier exports none.
    let domains: Vec<Option<&Value>> = artifacts
        .compute_units
        .iter()
        .map(|unit| unit.get("communication_domain"))
        .collect();
    let (sub, free) = (Value::from("sub"), Value::from("free"));
    assert_eq!(domains, [Some(&sub), Some(&sub), Some(&free)]);
    let identifiers: Vec<Option<&Value>> = artifacts
        .compute_units
        .iter()
        .map(|unit| unit.get("domain_id"))
        .collect();
    let two = Value::Int(2);
    assert_eq!(identifiers, [Some(&two), Some(&two), None]);
    assert!(!artifacts.compute_units[2].has("domain_id"));

    for mode in ["default", "solo"] {
        let structure = run.structure(mode);
        let metadata = structure.at("metadata");
        let units = metadata.at("compute_units");
        let domains = metadata.at("communication_domains");
        assert_eq!(units.named("sub_ecu").at("communication_domain").text(), "sub");
        assert_eq!(domains.named("sub").at("id"), &Value::Int(2));
        assert!(!units.named("sub_ecu").has("domain_id"));
        assert_eq!(units.named("main_ecu").at("communication_domain").text(), "sub");
        for unit in ["sub_ecu", "main_ecu"] {
            let launcher = read_text(&unit_launcher(&run, mode, unit));
            assert!(launcher.contains(r#"<set_env name="ROS_DOMAIN_ID" value="2"/>"#));
        }
    }
}

#[test]
fn test_launcher_rejects_an_identifier_that_is_no_ros_domain() {
    let tmp = TempDir::new("launcher_rejects_an_identifier_that_is_no_ros_domain");
    let workspace = stage_multi_with_domains(&tmp, 233);
    let failure = run_pipeline(&workspace, MULTI, tmp.root()).expect_err("the build has to fail");
    let message = failure.error.to_string();
    assert!(message.contains("identifier 233 is no ROS domain"), "{message}");
}
