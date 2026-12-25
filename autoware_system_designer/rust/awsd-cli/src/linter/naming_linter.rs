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

//! Naming convention linter for autoware_system_design_format files.

use awsd_base::{Error, Result, Value};
use awsd_model::model::config::ConfigType;
use awsd_model::model::fields;
use awsd_model::parser::data_validator::{entity_name_decode, entity_name_decode_value, split_package_qualifier};
use awsd_model::parser::yaml_parser::yaml_parser;

use crate::linter::report::LintResult;
use crate::python::path_name;

/// A text with the line feed `$` of a Python pattern leaves unmatched at its end taken off.
fn before_final_newline(text: &str) -> &str {
    text.strip_suffix('\n').unwrap_or(text)
}

/// True for the titlecase letters (Unicode category Lt), which are neither upper nor lower case.
fn is_titlecase(c: char) -> bool {
    matches!(
        c,
        '\u{1c5}' | '\u{1c8}' | '\u{1cb}' | '\u{1f2}' | '\u{1f88}'..='\u{1f8f}' | '\u{1f98}'..='\u{1f9f}'
            | '\u{1fa8}'..='\u{1faf}' | '\u{1fbc}' | '\u{1fcc}' | '\u{1ffc}'
    )
}

/// `text.islower()`: no upper or title case character and at least one lower case one.
fn str_islower(text: &str) -> bool {
    let mut cased = false;
    for c in text.chars() {
        if c.is_uppercase() || is_titlecase(c) {
            return false;
        }
        cased = cased || c.is_lowercase();
    }
    cased
}

/// One segment of a snake_case name: a lowercase letter, then lowercase letters, digits and underscores.
fn is_snake_segment(segment: &str) -> bool {
    let mut characters = segment.chars();
    matches!(characters.next(), Some(first) if first.is_ascii_lowercase())
        && characters.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// Linter for naming conventions.
#[derive(Clone, Copy, Debug, Default)]
pub struct NamingLinter;

impl NamingLinter {
    pub fn new() -> Self {
        NamingLinter
    }

    /// Lint naming conventions in the YAML file at `file_path`, adding errors and warnings to `result`.
    pub fn lint(&self, file_path: &str, result: &mut LintResult) -> Result<()> {
        let config = match yaml_parser().load_config(file_path) {
            Ok(config) => config,
            Err(error) => {
                result.error(format!("Failed to load YAML file: {}", error.message));
                return Ok(());
            }
        };

        // Skip name format checks for parameter_set files
        if path_name(file_path).ends_with(".parameter_set.yaml") {
            return Ok(());
        }

        // Check entity name format
        if fields::contains(&config, "name")? {
            let entity_name = fields::item(&config, "name")?;
            match NamingLinter::lint_entity_name(&config, entity_name, result) {
                Ok(true) => {}
                Ok(false) => return Ok(()),
                Err(error) => result.error(format!("Invalid entity name format: {}", error.message)),
            }
        }

        // Check instance names (for modules)
        if fields::contains(&config, "instances")? {
            if let Value::List(instances) = fields::item(&config, "instances")? {
                for instance in instances {
                    let Some(instance_name) = instance.as_map().and_then(|instance| instance.get("name")) else {
                        continue;
                    };
                    if !NamingLinter::is_snake_case(instance_name)? {
                        result.error(format!(
                            "Instance name '{instance_name}' should be in snake_case format (e.g., 'node_detector', \
                             'pointcloud_input')"
                        ));
                    }
                }
            }
        }

        // Check package field naming (for nodes); the provider field can be any type
        if fields::contains(&config, "package")? {
            if let Value::Map(pkg) = fields::item(&config, "package")? {
                if let Some(pkg_name) = pkg.get("name") {
                    if !NamingLinter::is_snake_case(pkg_name)? {
                        result.error(format!(
                            "Package name '{pkg_name}' should be in snake_case format (e.g., \
                             'autoware_system_designer_demo_nodes', 'robot_state_publisher')"
                        ));
                    }
                }
            }
        }

        // Check variant override/remove names
        NamingLinter::lint_variant_names(&config, result)
    }

    /// Check the format of the entity name of a file, by the rule of a base or of a variant. False for the name
    /// of a parameter set, which ends the checks of the file.
    fn lint_entity_name(config: &Value, entity_name: &Value, result: &mut LintResult) -> Result<bool> {
        let (name_part, type_part) = entity_name_decode_value(entity_name)?;
        let base_ref = fields::get_or_null(config, "base")?;

        if type_part == ConfigType::PARAMETER_SET {
            return Ok(false);
        }

        // Check entity name format based on base/variant
        if base_ref.truthy() {
            if !NamingLinter::is_allowed_variant_name(&name_part, base_ref) {
                let base_name = NamingLinter::get_base_name(base_ref);
                let base_hint = if base_name.is_empty() {
                    "OriginalName"
                } else {
                    base_name.as_str()
                };
                result.error(format!(
                    "Entity name '{name_part}' should be snake_case or '{base_hint}_snake_variant' for variant config"
                ));
            }
        } else if !NamingLinter::is_pascal_case(&name_part) {
            result.error(format!(
                "Entity name '{name_part}' should be in PascalCase format (e.g., 'DetectorA', 'MyModule')"
            ));
        }
        Ok(true)
    }

    /// Check if a string is in PascalCase format.
    ///
    /// PascalCase: Starts with uppercase letter, followed by alphanumeric characters.
    /// Examples: DetectorA, MyModule, Node123
    pub fn is_pascal_case(name: &str) -> bool {
        // Must start with uppercase letter; the rest is alphanumeric (no underscores, spaces, or special chars)
        let mut characters = before_final_newline(name).chars();
        matches!(characters.next(), Some(first) if first.is_ascii_uppercase())
            && characters.all(|c| c.is_ascii_alphanumeric())
    }

    /// Check if a text is in snake_case format.
    ///
    /// snake_case: Lowercase letters, numbers, and underscores. Must start with a letter.
    /// Examples: pointcloud_input, node_detector, my_port_123
    /// Also allows slash-delimited segments with snake_case each:
    /// Examples: lidar/front_lower/pointcloud, camera/camera0/image_raw
    pub fn is_snake_case_str(name: &str) -> bool {
        before_final_newline(name).split('/').all(is_snake_segment)
    }

    /// Check if a name a design file holds is in snake_case format.
    ///
    /// A name that is no text is read the way the checks of a text read it: an empty or null one is no
    /// snake_case, a list or a mapping is judged by its first item, and what cannot be read that way fails with
    /// the text of the Python exception.
    pub fn is_snake_case(name: &Value) -> Result<bool> {
        if !name.truthy() {
            return Ok(false);
        }

        // Must start with lowercase letter
        let first = match name {
            Value::Str(name) => return Ok(NamingLinter::is_snake_case_str(name)),
            Value::List(items) => items.first(),
            Value::Map(map) => Some(
                map.get_key(&Value::Int(0))
                    .ok_or_else(|| Error::unexpected_class("KeyError", "0"))?,
            ),
            other => {
                return Err(Error::unexpected_class(
                    "TypeError",
                    format!("'{}' object is not subscriptable", other.py_type_name()),
                ))
            }
        };
        match first {
            Some(Value::Str(first)) => {
                if !str_islower(first) {
                    return Ok(false);
                }
            }
            Some(other) => return Err(fields::PyError::attribute(other, "islower").into()),
            None => return Ok(false),
        }

        // The pattern of the segments takes a text only
        Err(Error::unexpected_class(
            "TypeError",
            format!("expected string or bytes-like object, got '{}'", name.py_type_name()),
        ))
    }

    /// Check variant name rules for temporary/variant configs.
    fn is_allowed_variant_name(name: &str, base_ref: &Value) -> bool {
        if NamingLinter::is_snake_case_str(name) {
            return true;
        }

        let base_name = NamingLinter::get_base_name(base_ref);
        if base_name.is_empty() {
            return false;
        }

        match name.strip_prefix(&format!("{base_name}_")) {
            Some(suffix) => !suffix.is_empty() && NamingLinter::is_snake_suffix(suffix),
            None => false,
        }
    }

    /// Allow lowercase/digits/underscores, leading digit OK.
    pub fn is_snake_suffix(name: &str) -> bool {
        let mut characters = before_final_newline(name).chars();
        matches!(characters.next(), Some(first) if first.is_ascii_lowercase() || first.is_ascii_digit())
            && characters.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    }

    /// Get base name from base field; empty when the field names no entity.
    fn get_base_name(base_ref: &Value) -> String {
        let Value::Str(base_ref) = base_ref else {
            return String::new();
        };
        match entity_name_decode(split_package_qualifier(base_ref).1) {
            Ok((base_name, _)) => base_name,
            Err(_) => String::new(),
        }
    }

    /// Lint naming conventions in variant override/remove blocks.
    fn lint_variant_names(config: &Value, result: &mut LintResult) -> Result<()> {
        if let Some(Value::Map(overrides)) = fields::get(config, "override")? {
            let checks = [
                ("inputs", "Override input", "name"),
                ("outputs", "Override output", "name"),
                ("param_values", "Override parameter", "name"),
                ("param_files", "Override parameter file", "name"),
                ("processes", "Override process", "name"),
                ("instances", "Override instance", "name"),
                ("variables", "Override variable", "name"),
                ("variable_files", "Override variable file", "name"),
                ("components", "Override component", "component"),
                ("inputs", "Override input", "name"),
                ("outputs", "Override output", "name"),
            ];
            for (section, label, key) in checks {
                NamingLinter::lint_named_list(overrides.get(section), result, label, key)?;
            }
        }

        if let Some(Value::Map(remove)) = fields::get(config, "remove")? {
            let checks = [
                ("inputs", "Remove input", "name"),
                ("outputs", "Remove output", "name"),
                ("param_values", "Remove parameter", "name"),
                ("param_files", "Remove parameter file", "name"),
                ("processes", "Remove process", "name"),
                ("instances", "Remove instance", "name"),
                ("variables", "Remove variable", "name"),
                ("components", "Remove component", "component"),
                ("inputs", "Remove input", "name"),
                ("outputs", "Remove output", "name"),
            ];
            for (section, label, key) in checks {
                NamingLinter::lint_named_list(remove.get(section), result, label, key)?;
            }
        }
        Ok(())
    }

    /// Lint snake_case for named list items.
    fn lint_named_list(items: Option<&Value>, result: &mut LintResult, label: &str, key: &str) -> Result<()> {
        let Some(Value::List(items)) = items else {
            return Ok(());
        };

        for item in items {
            let Some(name_value) = item.as_map().and_then(|item| item.get(key)) else {
                continue;
            };
            if !NamingLinter::is_snake_case(name_value)? {
                result.error(format!("{label} name '{name_value}' should be in snake_case format"));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use awsd_base::Map;

    #[test]
    fn a_snake_case_name_may_have_segments() {
        assert!(NamingLinter::is_snake_case_str("pointcloud_input"));
        assert!(NamingLinter::is_snake_case_str("lidar/front_lower/pointcloud"));
        assert!(NamingLinter::is_snake_case_str("my_port_123\n"));
        for name in ["", "/a", "a/", "a//b", "a/B", "a/1b", "A", "a b", "a\n\n"] {
            assert!(!NamingLinter::is_snake_case_str(name), "{name:?}");
        }
    }

    #[test]
    fn a_name_that_is_no_text_is_read_as_python_reads_it() {
        let message = |name: Value| NamingLinter::is_snake_case(&name).unwrap_err().message;
        for empty in [Value::Null, Value::Bool(false), Value::Int(0), Value::List(vec![])] {
            assert!(!NamingLinter::is_snake_case(&empty).unwrap());
        }
        assert_eq!(message(Value::Int(7)), "'int' object is not subscriptable");
        assert_eq!(message(Value::Bool(true)), "'bool' object is not subscriptable");
        assert_eq!(message(Value::Float(1.5)), "'float' object is not subscriptable");
        assert!(!NamingLinter::is_snake_case(&Value::from(vec!["Abc"])).unwrap());
        assert!(!NamingLinter::is_snake_case(&Value::from(vec!["123"])).unwrap());
        assert_eq!(
            message(Value::from(vec!["abc"])),
            "expected string or bytes-like object, got 'list'"
        );
        assert_eq!(
            message(Value::List(vec![Value::Int(1)])),
            "'int' object has no attribute 'islower'"
        );
        let mut map = Map::new();
        map.insert("a", "b");
        assert_eq!(message(Value::Map(map.clone())), "0");
        map.insert(Value::Int(0), "abc");
        assert_eq!(
            message(Value::Map(map)),
            "expected string or bytes-like object, got 'dict'"
        );
    }

    #[test]
    fn lower_case_is_what_python_calls_lower_case() {
        assert!(str_islower("abc 1"));
        assert!(!str_islower("123"));
        assert!(!str_islower("aBc"));
        assert!(!str_islower(""));
        assert!(!str_islower("a\u{1c5}"));
        assert!(str_islower("ß"));
    }
}
