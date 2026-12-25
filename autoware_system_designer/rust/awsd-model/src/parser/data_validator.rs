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

//! Names of entities and the check of an entity configuration against its schema and semantic rules.

use std::sync::OnceLock;

use awsd_base::{pyfmt, Error, Result, Value};
use awsd_schema::{get_semantic_checks, validate_against_schema, SchemaIssue};
use regex::Regex;

use crate::model::config::ConfigType;
use crate::model::fields;

/// Package-qualified entity reference: `<package>/<Name>.<type>`.
fn package_qualified_ref() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| Regex::new(r"^([a-z][a-z0-9_]*)/([^/]+)\z").expect("pattern"))
}

/// Split an entity reference into its package qualifier (None when bare) and the bare reference.
pub fn split_package_qualifier(entity_ref: &str) -> (Option<&str>, &str) {
    match package_qualified_ref().captures(entity_ref) {
        Some(captures) => match (captures.get(1), captures.get(2)) {
            (Some(package), Some(bare)) => (Some(package.as_str()), bare.as_str()),
            _ => (None, entity_ref),
        },
        None => (None, entity_ref),
    }
}

/// Decode entity name into name and type components: `my_node.module` is `("my_node", "module")`.
pub fn entity_name_decode(entity_name: &str) -> Result<(String, String)> {
    if entity_name.is_empty() {
        return Err(Error::validation(format!(
            "Config name must be a non-empty string, got: {entity_name}"
        )));
    }

    if !entity_name.contains('.') {
        return Err(Error::validation(format!(
            "Invalid entity name format: '{entity_name}'. Expected format: 'name.type'"
        )));
    }

    let parts: Vec<&str> = entity_name.split('.').collect();
    let [name, entity_type] = parts[..] else {
        return Err(Error::validation(format!(
            "Invalid entity name format: '{entity_name}'. Expected exactly one dot separator"
        )));
    };

    if pyfmt::strip(name).is_empty() {
        return Err(Error::validation(format!(
            "Config name cannot be empty in: '{entity_name}'"
        )));
    }

    if pyfmt::strip(entity_type).is_empty() {
        return Err(Error::validation(format!(
            "Config type cannot be empty in: '{entity_name}'"
        )));
    }

    if !ConfigType::get_all_types().contains(&entity_type) {
        return Err(Error::validation(format!(
            "Invalid entity type: '{entity_type}'. Valid types: {}",
            pyfmt::str_list_repr(&ConfigType::get_all_types())
        )));
    }

    Ok((pyfmt::strip(name).to_string(), pyfmt::strip(entity_type).to_string()))
}

/// `entity_name_decode` of a value a design file holds, which may be no string.
pub fn entity_name_decode_value(entity_name: &Value) -> Result<(String, String)> {
    match entity_name {
        Value::Str(text) => entity_name_decode(text),
        other => Err(Error::validation(format!(
            "Config name must be a non-empty string, got: {}",
            other.py_str()
        ))),
    }
}

fn format_schema_issues(issues: &[SchemaIssue]) -> String {
    issues
        .iter()
        .map(
            |issue| match issue.yaml_path.as_deref().filter(|path| !path.is_empty()) {
                Some(yaml_path) => format!("  - {} (yaml_path={yaml_path})", issue.message),
                None => format!("  - {}", issue.message),
            },
        )
        .collect::<Vec<_>>()
        .join("\n")
}

/// Check an entity configuration against the schema and the semantic rules of its type.
pub fn validate_entity(config: &Value, entity_type: &str, expected_type: &str, file_path: &str) -> Result<()> {
    if !config.truthy() {
        return Err(Error::validation(format!("Empty configuration file: {file_path}")));
    }
    if !fields::contains(config, "name")? {
        return Err(Error::validation(format!(
            "Field 'name' is required in entity configuration. File: {file_path}"
        )));
    }
    if !ConfigType::get_all_types().contains(&entity_type) {
        return Err(Error::validation(format!("Unknown entity type: {entity_type}")));
    }
    if entity_type != expected_type {
        return Err(Error::validation(format!(
            "Invalid entity type '{entity_type}'. Expected '{expected_type}'. File: {file_path}"
        )));
    }

    let format_version = fields::get(config, "autoware_system_design_format")?;
    let mut issues = validate_against_schema(config, Some(entity_type), format_version, None);
    if let Value::Map(config) = config {
        for check in get_semantic_checks(entity_type) {
            match check(config) {
                Ok(found) => issues.extend(found),
                Err(error) => {
                    return Err(Error::validation(format!("Semantic check error: {}", error.message)));
                }
            }
        }
    }

    if !issues.is_empty() {
        return Err(Error::validation(format!(
            "Schema validation failed for {file_path}:\n{}",
            format_schema_issues(&issues)
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reference_is_split_at_its_package_qualifier() {
        assert_eq!(split_package_qualifier("pkg_a/Demo.node"), (Some("pkg_a"), "Demo.node"));
        assert_eq!(split_package_qualifier("Demo.node"), (None, "Demo.node"));
        assert_eq!(split_package_qualifier("a/b/Demo.node"), (None, "a/b/Demo.node"));
        assert_eq!(split_package_qualifier("Pkg/Demo.node"), (None, "Pkg/Demo.node"));
        assert_eq!(split_package_qualifier("/abs/Demo.node"), (None, "/abs/Demo.node"));
        assert_eq!(split_package_qualifier("pkg/Demo\n"), (Some("pkg"), "Demo\n"));
    }

    #[test]
    fn an_entity_name_is_a_name_and_a_type() {
        assert_eq!(
            entity_name_decode("my_node.module").unwrap(),
            ("my_node".to_string(), "module".to_string())
        );
        let message = |name: &str| entity_name_decode(name).unwrap_err().message;
        assert_eq!(message(""), "Config name must be a non-empty string, got: ");
        assert_eq!(
            message("plain"),
            "Invalid entity name format: 'plain'. Expected format: 'name.type'"
        );
        assert_eq!(
            message("a.b.c"),
            "Invalid entity name format: 'a.b.c'. Expected exactly one dot separator"
        );
        assert_eq!(message(" .node"), "Config name cannot be empty in: ' .node'");
        assert_eq!(message("a. "), "Config type cannot be empty in: 'a. '");
        assert_eq!(
            message("a.launch"),
            "Invalid entity type: 'launch'. Valid types: ['node', 'module', 'parameter_set', 'system', \
             'ee_architecture', 'device']"
        );
        assert_eq!(
            entity_name_decode_value(&Value::Null).unwrap_err().message,
            "Config name must be a non-empty string, got: None"
        );
    }
}
