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

//! File naming linter for autoware_system_design_format files.

use awsd_base::{Result, Value};
use awsd_model::model::config::ConfigType;
use awsd_model::parser::data_validator::{entity_name_decode, split_package_qualifier};
use awsd_model::parser::yaml_parser::yaml_parser;

use crate::linter::report::LintResult;
use crate::python::path_name;

/// Valid entity file extensions and the entity type each one names.
const VALID_EXTENSIONS: [(&str, &str); 6] = [
    (".node.yaml", ConfigType::NODE),
    (".module.yaml", ConfigType::MODULE),
    (".system.yaml", ConfigType::SYSTEM),
    (".parameter_set.yaml", ConfigType::PARAMETER_SET),
    (".ee_architecture.yaml", ConfigType::EE_ARCHITECTURE),
    (".device.yaml", ConfigType::DEVICE),
];

/// A text with the line feed `$` of a Python pattern leaves unmatched at its end taken off.
fn before_final_newline(text: &str) -> &str {
    text.strip_suffix('\n').unwrap_or(text)
}

/// Linter for file naming conventions.
#[derive(Clone, Copy, Debug, Default)]
pub struct FileLinter;

impl FileLinter {
    pub fn new() -> Self {
        FileLinter
    }

    /// Lint file naming conventions of the file at `file_path`, adding errors and warnings to `result`.
    pub fn lint(&self, file_path: &str, result: &mut LintResult) -> Result<()> {
        let file_name = path_name(file_path);

        // Check if file has valid extension
        let Some((valid_extension, expected_type)) = VALID_EXTENSIONS.iter().find(|(ext, _)| file_name.ends_with(ext))
        else {
            let extensions: Vec<&str> = VALID_EXTENSIONS.iter().map(|(ext, _)| *ext).collect();
            result.error(format!(
                "File does not have a valid entity extension. Expected one of: {}",
                extensions.join(", ")
            ));
            return Ok(());
        };

        // Extract base name (without extension)
        let base_name = &file_name[..file_name.len() - valid_extension.len()];

        if *expected_type == ConfigType::PARAMETER_SET {
            return Ok(());
        }

        // Load config to detect base/variant naming rules
        let base_ref = match yaml_parser().load_config(file_path) {
            Ok(Value::Map(config)) => config.get("base").cloned().unwrap_or(Value::Null),
            _ => Value::Null,
        };

        // Check that file name matches expected pattern: Name.type.yaml
        if base_name.contains('.') {
            let parts: Vec<&str> = base_name.split('.').collect();
            if let [name_part, type_part] = parts[..] {
                if type_part != *expected_type {
                    result.error(format!(
                        "File name type part '{type_part}' does not match file extension type '{expected_type}'"
                    ));
                }
                if base_ref.truthy() {
                    if !FileLinter::is_allowed_variant_name(name_part, &base_ref) {
                        let base_hint = FileLinter::base_hint(&base_ref);
                        result.error(format!(
                            "Entity name '{name_part}' should be snake_case or '{base_hint}_snake_variant' for \
                             variant config"
                        ));
                    }
                } else if !FileLinter::is_pascal_case(name_part) {
                    result.error(format!(
                        "Entity name '{name_part}' should be in PascalCase format (e.g., 'DetectorA', 'MyModule')"
                    ));
                }
            } else {
                result.error(format!(
                    "File name '{base_name}' should be in format 'Name.type' (e.g., 'DetectorA.node', \
                     'MyModule.module')"
                ));
            }
        } else if base_ref.truthy() {
            // If no dot, the entire base name should be PascalCase
            // This handles the case where file is just Name.yaml (though not standard)
            if !FileLinter::is_allowed_variant_name(base_name, &base_ref) {
                let base_hint = FileLinter::base_hint(&base_ref);
                result.error(format!(
                    "File name '{base_name}' should be snake_case or '{base_hint}_snake_variant' for variant config"
                ));
            }
        } else if !FileLinter::is_pascal_case(base_name) {
            result.error(format!(
                "File name '{base_name}' should be in PascalCase format (e.g., 'DetectorA', 'MyModule')"
            ));
        }
        Ok(())
    }

    /// Name of the base a message proposes for a variant: the one its `base` field names, or a placeholder.
    fn base_hint(base_ref: &Value) -> String {
        let base_name = FileLinter::get_base_name(base_ref);
        if base_name.is_empty() {
            "OriginalName".to_string()
        } else {
            base_name
        }
    }

    /// Check if a string is in PascalCase format.
    ///
    /// PascalCase: Starts with uppercase letter, followed by alphanumeric characters, with no underscores or
    /// spaces. Examples: DetectorA, MyModule, Node123
    pub fn is_pascal_case(name: &str) -> bool {
        // Must start with uppercase letter; the rest is alphanumeric (no underscores, spaces, or special chars)
        let mut characters = before_final_newline(name).chars();
        matches!(characters.next(), Some(first) if first.is_ascii_uppercase())
            && characters.all(|c| c.is_ascii_alphanumeric())
    }

    /// Check if a string is in snake_case format.
    pub fn is_snake_case(name: &str) -> bool {
        let mut characters = before_final_newline(name).chars();
        matches!(characters.next(), Some(first) if first.is_ascii_lowercase())
            && characters.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    }

    /// Check variant name rules for temporary/variant configs.
    fn is_allowed_variant_name(name: &str, base_ref: &Value) -> bool {
        if FileLinter::is_snake_case(name) {
            return true;
        }

        let base_name = FileLinter::get_base_name(base_ref);
        if base_name.is_empty() {
            return false;
        }

        match name.strip_prefix(&format!("{base_name}_")) {
            Some(suffix) => !suffix.is_empty() && FileLinter::is_snake_suffix(suffix),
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_matched_as_the_patterns_match_them() {
        assert!(FileLinter::is_pascal_case("DetectorA"));
        assert!(FileLinter::is_pascal_case("Node123"));
        assert!(FileLinter::is_pascal_case("A\n"));
        for name in ["", "detector", "My_Module", "My Module", "Élan", "A\n\n", "9A"] {
            assert!(!FileLinter::is_pascal_case(name), "{name:?}");
        }
        assert!(FileLinter::is_snake_case("node_detector2"));
        assert!(FileLinter::is_snake_case("a\n"));
        for name in ["", "_a", "2a", "a/b", "aB", "a-b", "é"] {
            assert!(!FileLinter::is_snake_case(name), "{name:?}");
        }
        assert!(FileLinter::is_snake_suffix("2d_fast"));
        assert!(!FileLinter::is_snake_suffix("_x"));
        assert!(!FileLinter::is_snake_suffix(""));
    }

    #[test]
    fn a_variant_is_named_in_snake_case_or_after_its_base() {
        let base = Value::from("pkg/Detector.node");
        assert!(FileLinter::is_allowed_variant_name("detector_fast", &base));
        assert!(FileLinter::is_allowed_variant_name("Detector_fast", &base));
        assert!(FileLinter::is_allowed_variant_name("Detector_2x", &base));
        assert!(!FileLinter::is_allowed_variant_name("Detector_", &base));
        assert!(!FileLinter::is_allowed_variant_name("Detector_Fast", &base));
        assert!(!FileLinter::is_allowed_variant_name("Other_fast", &base));
        assert!(!FileLinter::is_allowed_variant_name(
            "Detector_fast",
            &Value::from("Detector")
        ));
        assert!(!FileLinter::is_allowed_variant_name("Detector_fast", &Value::Int(3)));
        assert_eq!(FileLinter::base_hint(&base), "Detector");
        assert_eq!(FileLinter::base_hint(&Value::from("a.b.c")), "OriginalName");
    }
}
