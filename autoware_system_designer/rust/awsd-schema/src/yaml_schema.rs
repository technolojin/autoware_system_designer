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

//! Checks of a design file: the JSON Schema of its format version and the semantic rules of its entity type.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use awsd_base::common::parameter_types::{is_supported_parameter_type, normalize_type_name};
use awsd_base::common::selectors::{
    observed_keys, observed_mode, observed_pattern, parse_selector, OBSERVED_KEYS, OBSERVED_LIST_KEYS,
};
use awsd_base::{pyfmt, Error, Map, Result, Value};
use regex::Regex;

use crate::format_version::{check_format_version, parse_format_version};
use crate::issue::SchemaIssue;
use crate::json_schema_loader::{load_schema, LoadSchemaError, UNCHECKED_ENTITY_TYPES};
use crate::jsonschema::{best_match, Validator};
use crate::system_checks::{communication_domain_issues, compute_unit_issues, domain_bridge_issues};

/// A semantic rule of an entity type: the issues of a design file, or the failure of reading its data.
pub type SemanticCheck = fn(&Map) -> Result<Vec<SchemaIssue>>;

fn jp_escape(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

/// Validators by the schema they hold; each entry keeps its schema, so the address stays the one of that schema.
fn validator_cache() -> &'static Mutex<HashMap<usize, Arc<Validator>>> {
    static VALIDATOR_CACHE: OnceLock<Mutex<HashMap<usize, Arc<Validator>>>> = OnceLock::new();
    VALIDATOR_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Validator for a schema, checked for the supported keywords once.
fn validator_for(schema: &Arc<Value>) -> std::result::Result<Arc<Validator>, String> {
    let key = Arc::as_ptr(schema) as usize;
    if let Some(validator) = validator_cache().lock().ok().and_then(|cache| cache.get(&key).cloned()) {
        return Ok(validator);
    }
    let validator = Arc::new(Validator::new(Arc::clone(schema))?);
    if let Ok(mut cache) = validator_cache().lock() {
        cache.insert(key, Arc::clone(&validator));
    }
    Ok(validator)
}

/// Most relevant violation of the schema, if any, as a SchemaIssue.
fn schema_issues(data: &Value, validator: std::result::Result<Arc<Validator>, String>) -> Vec<SchemaIssue> {
    let best = validator.and_then(|validator| {
        let errors = validator.iter_errors(data)?;
        Ok(best_match(&errors).map(|best| {
            let parts: Vec<String> = best.absolute_path.iter().map(Value::py_str).collect();
            let path = if parts.is_empty() {
                String::new()
            } else {
                format!("/{}", parts.join("/"))
            };
            (best.error.message.clone(), path)
        }))
    });
    match best {
        Err(error) => vec![SchemaIssue::new(format!("JSON Schema validation error: {error}"), "")],
        Ok(None) => Vec::new(),
        Ok(Some((message, path))) => vec![SchemaIssue::new(message, path)],
    }
}

/// Validate data against schema.
///
/// This function uses JSON Schema validation; the semantic checks are those of [`get_semantic_checks`].
///
/// # Arguments
/// * `data` - Data to validate
/// * `entity_type` - Entity type for JSON Schema loading
/// * `format_version` - Format version for JSON Schema loading: the value of the format field, null as none
/// * `json_schema_dict` - JSON Schema to validate against instead of the one of the entity type
pub fn validate_against_schema(
    data: &Value,
    entity_type: Option<&str>,
    format_version: Option<&Value>,
    json_schema_dict: Option<&Value>,
) -> Vec<SchemaIssue> {
    if !data.is_map() {
        return vec![SchemaIssue::new("Root must be a mapping/object", "")];
    }

    if let Some(json_schema_dict) = json_schema_dict.filter(|schema| !schema.is_null()) {
        let validator = Validator::new(Arc::new(json_schema_dict.clone())).map(Arc::new);
        return schema_issues(data, validator);
    }

    if let (Some(entity_type), Some(format_version)) = (entity_type, format_version.filter(|v| !v.is_null())) {
        let json_schema = match format_version {
            Value::Str(format_version) => load_schema(entity_type, format_version),
            // The unchecked types are read before the version is; any other type builds the path of the schema
            // file from the version, which takes a string.
            _ if UNCHECKED_ENTITY_TYPES.contains(&entity_type) => load_schema(entity_type, ""),
            other => {
                return vec![SchemaIssue::new(
                    format!(
                        "Failed to load JSON Schema: unsupported operand type(s) for /: 'PosixPath' and '{}'",
                        other.py_type_name()
                    ),
                    "",
                )];
            }
        };
        return match json_schema {
            Ok(json_schema) => schema_issues(data, validator_for(&json_schema)),
            Err(LoadSchemaError::FileNotFound(message)) => vec![SchemaIssue::new(message, "")],
            Err(error) => vec![SchemaIssue::new(format!("Failed to load JSON Schema: {error}"), "")],
        };
    }

    vec![SchemaIssue::new("No schema provided for validation", "")]
}

// -------------------------
// Semantic checks
// -------------------------

/// Items of `value or []` that can hold a mapping: those of a list.
///
/// A text or a mapping is iterated without a mapping among its items, a number or a bool that is not zero
/// cannot be iterated at all.
fn iterable(value: Option<&Value>) -> Result<&[Value]> {
    match value {
        Some(Value::List(items)) => Ok(items),
        Some(value @ (Value::Bool(_) | Value::Int(_) | Value::Float(_))) if value.truthy() => {
            Err(Error::unexpected_class(
                "TypeError",
                format!("'{}' object is not iterable", value.py_type_name()),
            ))
        }
        _ => Ok(&[]),
    }
}

fn is_true(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::Bool(true)))
}

fn node_semantics(config: &Map) -> Result<Vec<SchemaIssue>> {
    let launch = config.get("launch").and_then(Value::as_map);

    let mut issues: Vec<SchemaIssue> = Vec::new();
    let design_only = launch.map_or(false, |launch| launch.get_str("launch_state") == Some("design_only"));

    if let Some(launch) = launch {
        if design_only {
            let launch_settings: Vec<Value> = launch
                .keys()
                .filter(|key| key.as_str() != Some("launch_state"))
                .cloned()
                .collect();
            if !launch_settings.is_empty() {
                issues.push(SchemaIssue::new(
                    format!(
                        "A design_only node launches nothing; remove {} from its launch config",
                        Value::List(launch_settings).py_repr()
                    ),
                    "/launch",
                ));
            }
        } else if !["plugin", "executable", "ros2_launch_file"]
            .iter()
            .any(|key| launch.contains_key(key))
        {
            issues.push(SchemaIssue::new(
                "Launch config must have at least one of: 'plugin', 'executable', or 'ros2_launch_file'",
                "/launch",
            ));
        }
    }

    if config.contains_key("base") {
        let sections = [
            ("", Some(config)),
            ("/override", config.get("override").and_then(Value::as_map)),
            ("/remove", config.get("remove").and_then(Value::as_map)),
        ];
        for (path, section) in sections {
            if section.map_or(false, |section| section.contains_key("package")) {
                issues.push(SchemaIssue::new(
                    "A variant is built and launched from the package of its base; remove 'package'",
                    format!("{path}/package"),
                ));
            }
        }
    }

    // From format 0.5.0 the schema leaves the provider optional; a node that is built still needs one.
    let package = config.get("package").and_then(Value::as_map);
    if !design_only
        && package.map_or(false, |package| !package.contains_key("provider"))
        && declares_at_least(config, (0, 5, 0))
    {
        issues.push(SchemaIssue::new(
            "'provider' is required in the package of a node that is not design_only",
            "/package",
        ));
    }

    if is_true(config.get("debug")) {
        for section in ["publishers", "servers"] {
            for (idx, port) in iterable(config.get(section))?.iter().enumerate() {
                let Some(port) = port.as_map() else {
                    continue;
                };
                if port.get_some("global").is_some() {
                    issues.push(SchemaIssue::new(
                        format!(
                            "A debug node publishes no global topic; '{}' is global",
                            port.get("name").unwrap_or(&Value::Null)
                        ),
                        format!("/{section}/{idx}/global"),
                    ));
                }
            }
        }
    }

    issues.extend(debug_substitution_semantics(config)?);
    issues.extend(parameter_type_semantics(config.get("param_values"), "/param_values"));
    issues.extend(observed_substitution_semantics(
        config.get("param_values"),
        "/param_values",
    ));
    if let Some(Value::Map(overrides)) = config.get("override") {
        issues.extend(observed_substitution_semantics(
            overrides.get("param_values"),
            "/override/param_values",
        ));
    }
    Ok(issues)
}

/// `${observed ...}` substitutions of a node are those of one observer mode; a list one is the whole value.
fn observed_substitution_semantics(param_values: Option<&Value>, base_path: &str) -> Vec<SchemaIssue> {
    let Some(Value::List(param_values)) = param_values else {
        return Vec::new();
    };
    let substitution = |key: &&str| format!("${{observed {key}}}");
    let mut issues: Vec<SchemaIssue> = Vec::new();
    let mut keys: Vec<String> = Vec::new();
    let known: Vec<&str> = OBSERVED_KEYS
        .iter()
        .flat_map(|(_, mode_keys)| mode_keys.iter().copied())
        .collect();
    for (idx, param) in param_values.iter().enumerate() {
        let Some(param) = param.as_map() else {
            continue;
        };
        for field_name in ["default", "value"] {
            let Some(value) = param.get_str(field_name) else {
                continue;
            };
            let yaml_path = format!("{base_path}/{idx}/{field_name}");
            for found in observed_pattern().captures_iter(value) {
                let whole = found.get(0).map_or("", |m| m.as_str());
                let key = pyfmt::strip(found.get(1).map_or("", |m| m.as_str()));
                if !known.contains(&key) {
                    issues.push(SchemaIssue::new(
                        format!(
                            "'${{observed {key}}}' is unknown; one of {}",
                            known.iter().map(substitution).collect::<Vec<String>>().join(", ")
                        ),
                        yaml_path.clone(),
                    ));
                    continue;
                }
                keys.push(key.to_string());
                if OBSERVED_LIST_KEYS.contains(&key) && pyfmt::strip(value) != whole {
                    issues.push(SchemaIssue::new(
                        format!("'${{observed {key}}}' is a list, so it is the whole value"),
                        yaml_path.clone(),
                    ));
                }
            }
        }
    }
    if observed_mode(&keys) == Some("mixed") {
        let of_mode = |mode: &str| {
            observed_keys(mode)
                .unwrap_or(&[])
                .iter()
                .map(substitution)
                .collect::<Vec<String>>()
                .join(", ")
        };
        issues.push(SchemaIssue::new(
            format!(
                "A node takes the substitutions of a multiple observer ({}) or of a single one ({}), not both",
                of_mode("multiple"),
                of_mode("single")
            ),
            base_path,
        ));
    }
    issues
}

/// `${debug [output ...]}`; white space is what Python's `\s` matches.
fn debug_substitution() -> &'static Regex {
    static DEBUG_SUBSTITUTION: OnceLock<Regex> = OnceLock::new();
    DEBUG_SUBSTITUTION
        .get_or_init(|| Regex::new(r"\$\{debug(?:[\s\x1c-\x1f]+([^}]*))?\}").expect("debug substitution pattern"))
}

/// A ${debug [output ...]} default names debug outputs of the node, or stands for all of them.
fn debug_substitution_semantics(config: &Map) -> Result<Vec<SchemaIssue>> {
    if !config.contains_key("publishers") {
        return Ok(Vec::new());
    }
    let node_debug = is_true(config.get("debug"));
    let mut debug_outputs: Vec<&Value> = Vec::new();
    for port in iterable(config.get("publishers"))?.iter().filter_map(Value::as_map) {
        if node_debug || is_true(port.get("debug")) {
            let name = port.get("name").unwrap_or(&Value::Null);
            // The names are looked up, which takes a scalar.
            if name.is_list() || name.is_map() {
                return Err(Error::unexpected_class(
                    "TypeError",
                    format!("unhashable type: '{}'", name.py_type_name()),
                ));
            }
            debug_outputs.push(name);
        }
    }
    let mut issues: Vec<SchemaIssue> = Vec::new();
    for (idx, param) in iterable(config.get("param_values"))?.iter().enumerate() {
        let Some(param) = param.as_map() else {
            continue;
        };
        for key in ["default", "value"] {
            let Some(text) = param.get_str(key) else {
                continue;
            };
            for found in debug_substitution().captures_iter(text) {
                let whole = found.get(0).map_or("", |m| m.as_str());
                let names = found
                    .get(1)
                    .map_or("", |m| m.as_str())
                    .split(pyfmt::is_space)
                    .filter(|name| !name.is_empty());
                let unknown: Vec<&str> = names
                    .filter(|name| !debug_outputs.iter().any(|output| output.as_str() == Some(name)))
                    .collect();
                let message = if !unknown.is_empty() {
                    format!(
                        "'{whole}' names {}, which are no debug outputs of the node",
                        pyfmt::str_list_repr(&unknown)
                    )
                } else if debug_outputs.is_empty() {
                    format!("'{whole}' switches no debug output; the node has none")
                } else {
                    continue;
                };
                issues.push(SchemaIssue::new(message, format!("/param_values/{idx}/{key}")));
            }
        }
    }
    Ok(issues)
}

fn declares_at_least(config: &Map, version: (u64, u64, u64)) -> bool {
    let declared = config.get("autoware_system_design_format").unwrap_or(&Value::Null);
    parse_format_version(declared).map_or(false, |declared| declared.key() >= version)
}

fn parameter_set_semantics(config: &Map) -> Result<Vec<SchemaIssue>> {
    let mut issues = observation_semantics(config.get("observations"));
    let Some(Value::List(parameters)) = config.get("parameters") else {
        return Ok(issues);
    };

    for (idx, node_entry) in parameters.iter().enumerate() {
        let Some(node_entry) = node_entry.as_map() else {
            continue;
        };
        issues.extend(parameter_type_semantics(
            node_entry.get("param_values"),
            &format!("/parameters/{idx}/param_values"),
        ));
    }
    Ok(issues)
}

/// An observation names one node by its path, once per set, and its selector parses.
fn observation_semantics(observations: Option<&Value>) -> Vec<SchemaIssue> {
    let Some(Value::List(observations)) = observations else {
        return Vec::new();
    };
    let mut issues: Vec<SchemaIssue> = Vec::new();
    let mut seen: Vec<&str> = Vec::new();
    for (idx, entry) in observations.iter().enumerate() {
        let Some(entry) = entry.as_map() else {
            continue;
        };
        if let Some(node) = entry.get_str("node") {
            if node.contains(['*', '?', '[']) {
                issues.push(SchemaIssue::new(
                    format!("Observation node '{node}' is a pattern; an observation names one node"),
                    format!("/observations/{idx}/node"),
                ));
            } else if seen.contains(&node) {
                issues.push(SchemaIssue::new(
                    format!("Node '{node}' has two observations; a set gives a node one selection"),
                    format!("/observations/{idx}/node"),
                ));
            }
            seen.push(node);
        }
        if let Some(select) = entry.get("select") {
            if let Err(error) = parse_selector(select, "") {
                issues.push(SchemaIssue::new(
                    error.message,
                    format!("/observations/{idx}/select{}", error.path),
                ));
            }
        }
    }
    issues
}

fn parameter_type_semantics(parameters: Option<&Value>, base_path: &str) -> Vec<SchemaIssue> {
    let Some(Value::List(parameters)) = parameters else {
        return Vec::new();
    };

    let mut issues: Vec<SchemaIssue> = Vec::new();
    for (idx, param) in parameters.iter().enumerate() {
        let Some(raw_type) = param.as_map().and_then(|param| param.get_some("type")) else {
            continue;
        };
        let type_name = normalize_type_name(raw_type);
        if !is_supported_parameter_type(type_name.as_deref()) {
            issues.push(SchemaIssue::new(
                format!("Unsupported parameter type '{raw_type}'"),
                format!("{base_path}/{idx}/type"),
            ));
        }
    }
    issues
}

/// Check the `autoware_system_design_format` field for compatibility.
fn format_version_semantics(config: &Map) -> Result<Vec<SchemaIssue>> {
    let raw = config.get_some("autoware_system_design_format");
    let result = check_format_version(raw);

    // A missing version is reported, and so is a version this tool cannot read. A newer version is not: an
    // issue is a hard error to the caller, and the registry and the linter warn about a newer version.
    if raw.is_none() || !result.compatible {
        return Ok(vec![SchemaIssue::new(result.message, "/autoware_system_design_format")]);
    }
    Ok(Vec::new())
}

/// Port sections of a node or module by side; the ports of a side share one name space.
const PORT_SIDES: [[&str; 2]; 2] = [["subscribers", "clients"], ["publishers", "servers"]];

/// A port name is unique among the subscribers and clients, and among the publishers and servers.
fn port_name_semantics(config: &Map) -> Result<Vec<SchemaIssue>> {
    let mut issues: Vec<SchemaIssue> = Vec::new();
    let sections = [
        ("", Some(config)),
        ("/override", config.get("override").and_then(Value::as_map)),
    ];
    for (base_path, section) in sections {
        let Some(section) = section else {
            continue;
        };
        for side in PORT_SIDES {
            let mut seen: Vec<(&str, &str)> = Vec::new();
            for key in side {
                let ports = section.get(key).map_or(&[][..], Value::items);
                for (idx, port) in ports.iter().enumerate() {
                    let Some(name) = port.as_map().and_then(|port| port.get_str("name")) else {
                        continue;
                    };
                    match seen.iter().find(|(seen_name, _)| *seen_name == name) {
                        Some((_, holder)) => issues.push(SchemaIssue::new(
                            format!(
                                "Duplicate port name '{name}' in '{key}': '{holder}' holds it already; \
                                 {} share one name space",
                                side.join(" and ")
                            ),
                            format!("{base_path}/{key}/{idx}/name"),
                        )),
                        None => seen.push((name, key)),
                    }
                }
            }
        }
    }
    Ok(issues)
}

/// A root key of a system is a field of the format or the section of a declared mode.
///
/// A variant file sets the sections of its modes under 'override'.
fn system_root_key_semantics(config: &Map) -> Result<Vec<SchemaIssue>> {
    let version = config
        .get("autoware_system_design_format")
        .unwrap_or(&Value::Null)
        .py_str();
    let Ok(schema) = load_schema("system", &version) else {
        return Ok(Vec::new());
    };
    let fields = schema.get("properties").and_then(Value::as_map);
    let variant = config.contains_key("base");
    let mut declared: Vec<Value> = Vec::new();
    if !variant {
        for mode in iterable(config.get("modes"))?.iter().filter_map(Value::as_map) {
            declared.push(mode.get("name").cloned().unwrap_or(Value::Null));
        }
    }
    let mut issues: Vec<SchemaIssue> = Vec::new();
    for key in config.keys() {
        if fields.map_or(false, |fields| key.is_str() && fields.contains(key)) || declared.contains(key) {
            continue;
        }
        let message = if variant {
            format!("Unknown key '{key}': no field of a system; a variant sets a mode section under 'override'")
        } else {
            format!(
                "Unknown key '{key}': no field of a system and no declared mode; declared modes: {}",
                Value::List(declared.clone()).py_repr()
            )
        };
        issues.push(SchemaIssue::new(message, format!("/{}", jp_escape(&key.py_str()))));
    }
    Ok(issues)
}

/// Compute unit rules over the components of the system and of every mode section.
///
/// A variant file inherits the declaration from its base, so its components are checked against the resolved
/// system at build time instead.
fn system_compute_unit_semantics(config: &Map) -> Result<Vec<SchemaIssue>> {
    if config.contains_key("base") {
        return Ok(Vec::new());
    }
    let mut sections: Vec<(String, Option<&Value>)> = vec![("/components".to_string(), config.get("components"))];
    for mode in iterable(config.get("modes"))? {
        let Some(mode_name) = mode.as_map().and_then(|mode| mode.get_str("name")) else {
            continue;
        };
        let section = config.get(mode_name).and_then(Value::as_map);
        if let Some(Value::Map(overrides)) = section.and_then(|section| section.get("override")) {
            sections.push((
                format!("/{}/override/components", jp_escape(mode_name)),
                overrides.get("components"),
            ));
        }
    }
    Ok(compute_unit_issues(config.get("compute_units"), &sections))
}

/// Communication domain rules; a variant file is checked on the resolved system at build time.
fn system_communication_domain_semantics(config: &Map) -> Result<Vec<SchemaIssue>> {
    if config.contains_key("base") {
        return Ok(Vec::new());
    }
    communication_domain_issues(config.get("communication_domains"), config.get("compute_units"))
}

/// Domain bridge rules; a variant file is checked on the resolved system at build time.
fn system_domain_bridge_semantics(config: &Map) -> Result<Vec<SchemaIssue>> {
    if config.contains_key("base") {
        return Ok(Vec::new());
    }
    domain_bridge_issues(
        config.get("domain_bridges"),
        config.get("communication_domains"),
        config.get("compute_units"),
        None,
    )
}

/// A variant sets the fields of its base under 'override', which is a mapping, as 'remove' is.
fn variant_forbidden_root_fields_semantics(
    config: &Map,
    forbidden_fields: &[&str],
    message_prefix: &str,
) -> Result<Vec<SchemaIssue>> {
    if !config.contains_key("base") {
        return Ok(Vec::new());
    }

    let mut issues: Vec<SchemaIssue> = Vec::new();
    if config.get("override").map_or(false, |overrides| !overrides.is_map()) {
        issues.push(SchemaIssue::new("'override' must be a dictionary", "/override"));
    }
    if config.get("remove").map_or(false, |removes| !removes.is_map()) {
        issues.push(SchemaIssue::new("'remove' must be a dictionary", "/remove"));
    }

    for key in forbidden_fields {
        if config.contains_key(key) {
            issues.push(SchemaIssue::new(
                format!("{message_prefix}: field '{key}' must be under 'override' in variant config"),
                format!("/{}", jp_escape(key)),
            ));
        }
    }
    Ok(issues)
}

fn node_variant_semantics(config: &Map) -> Result<Vec<SchemaIssue>> {
    let forbidden_fields = [
        "launch",
        "debug",
        "subscribers",
        "publishers",
        "servers",
        "clients",
        "param_files",
        "param_values",
        "processes",
    ];
    variant_forbidden_root_fields_semantics(config, &forbidden_fields, "Variant rule")
}

fn module_variant_semantics(config: &Map) -> Result<Vec<SchemaIssue>> {
    let forbidden_fields = [
        "instances",
        "subscribers",
        "publishers",
        "servers",
        "clients",
        "connections",
    ];
    variant_forbidden_root_fields_semantics(config, &forbidden_fields, "Variant rule")
}

fn system_variant_semantics(config: &Map) -> Result<Vec<SchemaIssue>> {
    let forbidden_fields = [
        "modes",
        "parameter_sets",
        "communication_domains",
        "compute_units",
        "domain_bridges",
        "peripherals",
        "components",
        "connections",
        "node_groups",
        "remaps",
        "global_parameters",
        "debug_level",
        "arguments",
        "variables",
        "variable_files",
    ];
    variant_forbidden_root_fields_semantics(config, &forbidden_fields, "Variant rule")
}

fn ee_architecture_variant_semantics(config: &Map) -> Result<Vec<SchemaIssue>> {
    let forbidden_fields = [
        "networks",
        "devices",
        "connections",
        "time_sync",
        "bindings",
        "main_environment",
    ];
    variant_forbidden_root_fields_semantics(config, &forbidden_fields, "Variant rule")
}

/// Get semantic check functions for an entity type.
///
/// Semantic checks are cross-field validation rules that cannot be expressed in JSON Schema (e.g., "at least
/// one of X, Y, or Z"). A check fails where it cannot read the data at all, such as a number where it walks a
/// list.
///
/// # Arguments
/// * `entity_type` - Entity type (node, module, system, parameter_set)
pub fn get_semantic_checks(entity_type: &str) -> &'static [SemanticCheck] {
    match entity_type {
        "node" => &[
            format_version_semantics,
            node_semantics,
            port_name_semantics,
            node_variant_semantics,
        ],
        "module" => &[format_version_semantics, port_name_semantics, module_variant_semantics],
        "parameter_set" => &[format_version_semantics, parameter_set_semantics],
        "system" => &[
            format_version_semantics,
            system_root_key_semantics,
            system_compute_unit_semantics,
            system_communication_domain_semantics,
            system_domain_bridge_semantics,
            system_variant_semantics,
        ],
        "ee_architecture" => &[format_version_semantics, ee_architecture_variant_semantics],
        _ => &[format_version_semantics],
    }
}
