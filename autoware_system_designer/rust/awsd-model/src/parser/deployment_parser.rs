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

//! Parser of deployments tables: the system a table deploys and the deploys it lists.

use std::cmp::Ordering;

use awsd_base::paths::canonical_path;
use awsd_base::{ospath, pyfmt, Error, Logger, Map, Result, Value};

use crate::parser::data_validator::{entity_name_decode, split_package_qualifier};
use crate::parser::yaml_parser::yaml_parser;

static LOGGER: Logger = Logger::new("autoware_system_designer.parser.deployment_parser");

const TABLE_KEYS: [&str; 4] = [
    "autoware_system_design_format",
    "base",
    "ee_architectures",
    "deploy_list",
];
const DEPLOY_KEYS: [&str; 3] = ["name", "arguments", "ee_architecture"];

/// Order of two keys as Python sorts them; None for keys of types Python does not compare.
fn compare_keys(left: &Value, right: &Value) -> Option<Ordering> {
    let number = |value: &Value| match value {
        Value::Bool(flag) => Some(f64::from(u8::from(*flag))),
        Value::Int(number) => Some(*number as f64),
        Value::Float(number) => Some(*number),
        _ => None,
    };
    match (left, right) {
        (Value::Str(left), Value::Str(right)) => Some(left.cmp(right)),
        (Value::Int(left), Value::Int(right)) => Some(left.cmp(right)),
        _ => number(left)?.partial_cmp(&number(right)?),
    }
}

/// The keys of a mapping outside `known`, sorted: `sorted(set(mapping) - set(known))`.
///
/// Keys of types Python does not compare fail as its sort does. Which pair Python names depends on the order
/// of its set, so the pair named here is the first one in the order of the mapping.
pub(crate) fn unknown_keys(mapping: &Map, known: &[&str]) -> Result<Vec<Value>> {
    let mut unknown: Vec<Value> = mapping
        .keys()
        .filter(|key| !matches!(key, Value::Str(text) if known.contains(&text.as_str())))
        .cloned()
        .collect();
    for pair in unknown.windows(2) {
        if compare_keys(&pair[1], &pair[0]).is_none() {
            return Err(Error::unexpected_class(
                "TypeError",
                format!(
                    "'<' not supported between instances of '{}' and '{}'",
                    pair[1].py_type_name(),
                    pair[0].py_type_name()
                ),
            ));
        }
    }
    unknown.sort_by(|left, right| compare_keys(left, right).unwrap_or(Ordering::Equal));
    Ok(unknown)
}

/// `Path(text).suffix`: the last suffix of the last component.
fn path_suffix(path: &str) -> &str {
    let name = ospath::basename(path);
    match name.rfind('.') {
        Some(index) if index > 0 && index < name.len() - 1 => &name[index..],
        _ => "",
    }
}

/// System name of a target; a package-qualified entity reference keeps its qualifier.
pub fn normalize_system_name(system_ref: &str) -> Result<String> {
    let (mut package, mut bare_ref) = split_package_qualifier(system_ref);
    if package.is_none() || bare_ref.ends_with(".yaml") {
        package = None;
        bare_ref = ospath::basename(system_ref);
    }
    if let Some(stripped) = bare_ref.strip_suffix(".yaml") {
        bare_ref = stripped;
    }
    let decoded;
    if bare_ref.contains('.') {
        decoded = entity_name_decode(bare_ref)?.0;
        bare_ref = &decoded;
    }
    Ok(match package {
        Some(package) if !package.is_empty() => format!("{package}/{bare_ref}"),
        _ => bare_ref.to_string(),
    })
}

pub fn resolve_deployments_path(input_path: &str) -> Result<String> {
    let mut candidate = ospath::pathlib_str(input_path);
    if path_suffix(&candidate) != ".yaml" {
        candidate = ospath::pathlib_str(&format!("{input_path}.yaml"));
    }

    if ospath::exists(&candidate) && ospath::is_file(&candidate) {
        return Ok(canonical_path(&candidate));
    }

    Err(Error::validation(format!(
        "Deployments table file not found: {candidate}. \
         Pass an existing '*.deployments.yaml' path to the build target."
    )))
}

/// The system a deployments table deploys, its deploys (each a mapping of `name`, `arguments` and, when it names
/// one, `ee_architecture`) and the E/E architectures it lists.
pub fn parse_deployments_list(deployments_path: &str) -> Result<(String, Vec<Value>, Vec<String>)> {
    let config_yaml = yaml_parser().load_config(deployments_path)?;
    let Value::Map(config_yaml) = &config_yaml else {
        return Err(Error::validation(format!(
            "Invalid deployments table format: {deployments_path}"
        )));
    };

    let unknown = unknown_keys(config_yaml, &TABLE_KEYS)?;
    if !unknown.is_empty() {
        return Err(Error::validation(format!(
            "Unknown key(s) {} in deployments table; supported: {}: {deployments_path}",
            Value::List(unknown).py_repr(),
            pyfmt::str_list_repr(&TABLE_KEYS)
        )));
    }

    let base = match config_yaml.get("base") {
        Some(Value::Str(base)) if !base.is_empty() => base.clone(),
        _ => {
            return Err(Error::validation(format!(
                "Deployments table must define non-empty 'base' (string): {deployments_path}"
            )));
        }
    };

    let no_deploys = Vec::new();
    let raw_deploy_list = match config_yaml.get("deploy_list") {
        None => &no_deploys,
        Some(Value::List(deploys)) => deploys,
        Some(_) => {
            return Err(Error::validation(format!(
                "'deploy_list' must be a list in deployments table: {deployments_path}"
            )));
        }
    };

    let mut deploy_list: Vec<Value> = Vec::new();
    for (idx, item) in raw_deploy_list.iter().enumerate() {
        let Value::Map(item) = item else {
            return Err(Error::validation(format!(
                "deploy_list[{idx}] must be an object in deployments table: {deployments_path}"
            )));
        };
        let name = match item.get("name") {
            Some(Value::Str(name)) if !name.is_empty() => name,
            _ => {
                return Err(Error::validation(format!(
                    "deploy_list[{idx}] requires non-empty 'name' in deployments table: {deployments_path}"
                )));
            }
        };
        let unknown = unknown_keys(item, &DEPLOY_KEYS)?;
        if !unknown.is_empty() {
            return Err(Error::validation(format!(
                "Unknown key(s) {} in deploy_list[{idx}]; supported: {}: {deployments_path}",
                Value::List(unknown).py_repr(),
                pyfmt::str_list_repr(&DEPLOY_KEYS)
            )));
        }
        let arguments = match item.get("arguments") {
            None | Some(Value::Null) => Value::List(Vec::new()),
            Some(arguments @ Value::List(_)) => arguments.clone(),
            Some(_) => {
                return Err(Error::validation(format!(
                    "deploy_list[{idx}].arguments must be a list in deployments table: {deployments_path}"
                )));
            }
        };
        let mut entry = Map::new();
        entry.insert("name", name.clone());
        entry.insert("arguments", arguments);
        match item.get_some("ee_architecture") {
            None => {}
            Some(Value::Str(ee_architecture)) if !ee_architecture.is_empty() => {
                entry.insert("ee_architecture", ee_architecture.clone());
            }
            Some(_) => LOGGER.warning(format!(
                "Ignoring deploy_list[{idx}].ee_architecture, which is no entity name, in deployments table: \
                 {deployments_path}"
            )),
        }
        deploy_list.push(Value::Map(entry));
    }

    let listed = match config_yaml.get("ee_architectures") {
        Some(Value::List(listed)) => listed.clone(),
        Some(other) if other.truthy() => vec![other.clone()],
        _ => Vec::new(),
    };
    let named: Vec<String> = listed
        .iter()
        .filter_map(|name| name.as_str().filter(|name| !name.is_empty()).map(str::to_string))
        .collect();
    if named.len() != listed.len() {
        LOGGER.warning(format!(
            "Ignoring 'ee_architectures' entries that are no entity names in deployments table: {deployments_path}"
        ));
    }

    Ok((base, deploy_list, named))
}

#[cfg(test)]
mod tests {
    use awsd_base::vmap;

    use super::*;

    #[test]
    fn unknown_keys_are_sorted() {
        let Value::Map(mapping) = vmap!("zeta" => 1i64, "base" => 2i64, "alpha" => 3i64) else {
            panic!("a mapping");
        };
        let unknown = unknown_keys(&mapping, &TABLE_KEYS).unwrap();
        assert_eq!(Value::List(unknown).py_repr(), "['alpha', 'zeta']");
        let Value::Map(mixed) = vmap!("zeta" => 1i64, 5i64 => 2i64) else {
            panic!("a mapping");
        };
        assert_eq!(
            unknown_keys(&mixed, &TABLE_KEYS).unwrap_err().message,
            "'<' not supported between instances of 'int' and 'str'"
        );
    }

    #[test]
    fn a_path_has_the_suffix_pathlib_gives_it() {
        assert_eq!(path_suffix("/a/b/fleet.deployments.yaml"), ".yaml");
        assert_eq!(path_suffix("/a/b/fleet.deployments"), ".deployments");
        assert_eq!(path_suffix("/a.b/fleet"), "");
        assert_eq!(path_suffix(".yaml"), "");
        assert_eq!(path_suffix("x."), "");
    }
}
