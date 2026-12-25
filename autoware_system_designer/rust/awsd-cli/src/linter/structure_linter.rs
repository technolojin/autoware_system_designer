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

//! Structure and schema linter for autoware_system_design_format files.
//!
//! This linter validates YAML against schema definitions (single source of truth) and reports errors with YAML
//! locations when available.

use std::path::PathBuf;

use awsd_base::{format_source, Result, SourceLocation, SourceMap, Value};
use awsd_model::model::fields;
use awsd_model::parser::data_validator::{entity_name_decode, entity_name_decode_value};
use awsd_model::parser::yaml_parser::yaml_parser;
use awsd_schema::format_version::{check_format_version_against, VersionCheckResult};
use awsd_schema::json_schema_loader::{load_schema, LoadSchemaError, UNCHECKED_ENTITY_TYPES};
use awsd_schema::{get_semantic_checks, get_supported_format_version, validate_against_schema, SemanticVersion};

use crate::linter::report::LintResult;
use crate::python::path_stem;

/// Place of a YAML path in a document, without a file.
fn lookup_source(source_map: &SourceMap, yaml_path: Option<&str>) -> SourceLocation {
    SourceLocation::of(Some(source_map), None, yaml_path)
}

/// Suffix of a message naming a place of the linted file.
fn source_suffix(file_path: &str, location: &SourceLocation) -> String {
    format_source(Some(&SourceLocation {
        file_path: Some(PathBuf::from(file_path)),
        ..location.clone()
    }))
}

/// A design file as the parser read it.
struct Document<'a> {
    file_path: &'a str,
    config: &'a Value,
    source_map: &'a SourceMap,
}

/// Linter for structure and schema validation.
#[derive(Clone, Copy, Debug)]
pub struct StructureLinter {
    /// Format version the files are checked against: the one this tool supports.
    supported: SemanticVersion,
}

impl Default for StructureLinter {
    fn default() -> Self {
        StructureLinter::new()
    }
}

impl StructureLinter {
    /// Initialize the structure linter.
    pub fn new() -> Self {
        StructureLinter {
            supported: get_supported_format_version(),
        }
    }

    /// The linter of a tool that supports the format version `supported`.
    #[cfg(test)]
    pub fn supporting(supported: SemanticVersion) -> Self {
        StructureLinter { supported }
    }

    /// Lint structure and schema of the YAML file at `file_path`, adding errors and warnings to `result`.
    pub fn lint(&self, file_path: &str, result: &mut LintResult) -> Result<()> {
        let (config, source_map) = match yaml_parser().load_config_with_source(file_path) {
            Ok(loaded) => loaded,
            Err(error) => {
                result.error(format!("Failed to load YAML file: {}", error.message));
                return Ok(());
            }
        };

        // Check format version compatibility
        let raw_version = config
            .as_map()
            .and_then(|config| config.get("autoware_system_design_format"))
            .filter(|version| !version.is_null());
        let ver_result = check_format_version_against(raw_version, self.supported);
        let ver_loc = lookup_source(&source_map, Some("/autoware_system_design_format"));
        if raw_version.is_none() {
            // Missing version → warning
            result.add_warning(
                ver_result.message.as_str(),
                ver_loc.line,
                ver_loc.column,
                ver_loc.yaml_path.as_deref(),
            );
        } else if !ver_result.compatible {
            // Major version mismatch → error (must stop)
            result.add_error(
                format!("{}{}", ver_result.message, source_suffix(file_path, &ver_loc)),
                ver_loc.line,
                ver_loc.column,
                ver_loc.yaml_path.as_deref(),
            );
        } else if ver_result.newer {
            // File version is newer than tool → warning
            result.add_warning(
                format!("{}{}", ver_result.message, source_suffix(file_path, &ver_loc)),
                ver_loc.line,
                ver_loc.column,
                ver_loc.yaml_path.as_deref(),
            );
        }

        // Determine entity type from filename: the file name without the .yaml extension
        let file_stem = path_stem(file_path);
        let (file_entity_name, file_entity_type) = match entity_name_decode(&file_stem) {
            Ok(decoded) => decoded,
            Err(error) => {
                result.error(format!("Invalid file name format: {}", error.message));
                return Ok(());
            }
        };

        // Validate entity name matches filename
        if !fields::contains(&config, "name")? {
            let name_loc = lookup_source(&source_map, Some("/name"));
            result.add_error(
                "Missing required field 'name'",
                name_loc.line,
                name_loc.column,
                name_loc.yaml_path.as_deref(),
            );
            return Ok(());
        }

        let document = Document {
            file_path,
            config: &config,
            source_map: &source_map,
        };
        let file_entity = (file_entity_name.as_str(), file_entity_type.as_str());
        if let Err(error) = StructureLinter::lint_entity(&document, raw_version, &ver_result, file_entity, result) {
            result.error(format!("Error validating entity name: {}", error.message));
        }
        Ok(())
    }

    /// Check the name of the entity against the name of its file, and the entity against the schema and the
    /// semantic rules of its type.
    fn lint_entity(
        document: &Document,
        raw_version: Option<&Value>,
        ver_result: &VersionCheckResult,
        (file_entity_name, file_entity_type): (&str, &str),
        result: &mut LintResult,
    ) -> Result<()> {
        let Document {
            file_path,
            config,
            source_map,
        } = *document;
        let (entity_name, entity_type) = entity_name_decode_value(fields::item(config, "name")?)?;
        let name_loc = lookup_source(source_map, Some("/name"));

        // Check entity name matches filename
        if entity_name != file_entity_name {
            result.add_error(
                format!(
                    "Entity name '{entity_name}' does not match file name '{file_entity_name}'.{}",
                    source_suffix(file_path, &name_loc)
                ),
                name_loc.line,
                name_loc.column,
                name_loc.yaml_path.as_deref(),
            );
        }

        // Check entity type matches file extension
        if entity_type != file_entity_type {
            result.add_error(
                format!(
                    "Entity type '{entity_type}' does not match file extension type '{file_entity_type}'.{}",
                    source_suffix(file_path, &name_loc)
                ),
                name_loc.line,
                name_loc.column,
                name_loc.yaml_path.as_deref(),
            );
        }

        // Schema-driven validation using JSON Schema (single source of truth)
        let default_version = Value::from("0.2.0"); // Default to 0.2.0 if not specified
        let format_version = raw_version
            .filter(|version| version.truthy())
            .unwrap_or(&default_version);

        // Load JSON Schema
        let loaded = match format_version {
            Value::Str(format_version) => load_schema(&entity_type, format_version).map(drop),
            // The unchecked types have their schema whatever the version is; for any other type the version
            // names the folder of the schema file, which takes a text.
            _ if UNCHECKED_ENTITY_TYPES.contains(&entity_type.as_str()) => Ok(()),
            other => Err(LoadSchemaError::Value(format!(
                "unsupported operand type(s) for /: 'PosixPath' and '{}'",
                other.py_type_name()
            ))),
        };
        match loaded {
            Ok(()) => {}
            Err(LoadSchemaError::FileNotFound(message)) => {
                result.error(format!("Schema file not found: {message}"));
                return Ok(());
            }
            Err(error) => {
                result.error(format!("Failed to load schema: {error}"));
                return Ok(());
            }
        }

        // Validate against JSON Schema: the schema loaded above, which the schema checks keep compiled
        let schema_issues = validate_against_schema(config, Some(&entity_type), Some(format_version), None);

        // Run semantic checks (cross-field validation that JSON Schema can't express)
        let mut semantic_issues = Vec::new();
        if let Value::Map(config) = config {
            for check in get_semantic_checks(&entity_type) {
                match check(config) {
                    Ok(issues) => semantic_issues.extend(issues),
                    Err(error) => result.error(format!("Semantic check error: {}", error.message)),
                }
            }
        }

        // Schema errors in a file of a newer format version may come from features this tool lacks.
        let upgrade_hint = if ver_result.newer {
            let version = |version: Option<SemanticVersion>| version.map_or("None".to_string(), |v| v.to_string());
            format!(
                " [declared format {} is newer than the supported {}; upgrade autoware_system_designer]",
                version(ver_result.file_version),
                version(ver_result.supported_version)
            )
        } else {
            String::new()
        };

        // Report issues
        let reported = schema_issues
            .iter()
            .map(|issue| (issue, upgrade_hint.as_str()))
            .chain(semantic_issues.iter().map(|issue| (issue, "")));
        for (issue, hint) in reported {
            // Skip format-version issues here; already reported above with proper warning/error distinction.
            if issue.yaml_path.as_deref() == Some("/autoware_system_design_format") {
                continue;
            }
            let loc = lookup_source(source_map, issue.yaml_path.as_deref());
            result.add_error(
                format!("{}{hint}{}", issue.message, source_suffix(file_path, &loc)),
                loc.line,
                loc.column,
                loc.yaml_path.as_deref(),
            );
        }
        Ok(())
    }
}
