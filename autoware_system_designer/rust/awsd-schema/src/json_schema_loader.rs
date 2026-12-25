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

//! JSON Schema loader for `autoware_system_design_format` validation.
//!
//! The schema files of the Python package (`schema/<version>/<entity_type>.json`) are embedded at compile time;
//! a path in a message is the path of the file below that schema directory.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, OnceLock};

use awsd_base::{json, Map, Value};

use crate::format_version::{parse_format_version_str, SemanticVersion};

include!(concat!(env!("OUT_DIR"), "/schema_files.rs"));

/// Key of a schema file that is a patch over an earlier version of the same entity type.
pub const BASE_KEY: &str = "$base";

/// Experimental entity types (E/E architecture) whose format is still open; only the root has to be a mapping.
pub const UNCHECKED_ENTITY_TYPES: [&str; 2] = ["ee_architecture", "device"];

/// Why a schema does not load.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadSchemaError {
    /// No schema file for the entity type and version.
    FileNotFound(String),
    /// A schema file that is no JSON.
    JsonDecode(String),
    /// A schema file that is no object, or a patch naming a base that is missing or not earlier than the patch.
    Value(String),
}

impl LoadSchemaError {
    pub fn message(&self) -> &str {
        match self {
            LoadSchemaError::FileNotFound(message)
            | LoadSchemaError::JsonDecode(message)
            | LoadSchemaError::Value(message) => message,
        }
    }
}

impl fmt::Display for LoadSchemaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for LoadSchemaError {}

/// Schema files by version folder and entity type, and the schemas composed from them so far.
pub struct SchemaStore {
    files: Vec<(String, String, String)>,
    cache: Mutex<HashMap<String, Arc<Value>>>,
}

impl SchemaStore {
    /// Store of `(version folder, entity type, text)` files.
    pub fn new<V: Into<String>, E: Into<String>, T: Into<String>>(files: impl IntoIterator<Item = (V, E, T)>) -> Self {
        SchemaStore {
            files: files
                .into_iter()
                .map(|(v, e, t)| (v.into(), e.into(), t.into()))
                .collect(),
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// The schema files embedded into the crate.
    pub fn embedded() -> &'static SchemaStore {
        static EMBEDDED: OnceLock<SchemaStore> = OnceLock::new();
        EMBEDDED.get_or_init(|| SchemaStore::new(SCHEMA_FILES.iter().copied()))
    }

    /// Version folders and entity types of the files, in the order of the store.
    pub fn files(&self) -> impl Iterator<Item = (&str, &str)> {
        self.files
            .iter()
            .map(|(version, entity_type, _)| (version.as_str(), entity_type.as_str()))
    }

    /// Text of the file of a version folder and entity type, if the store holds it.
    pub fn text(&self, entity_type: &str, version: &str) -> Option<&str> {
        self.files
            .iter()
            .find(|(v, e, _)| v == version && e == entity_type)
            .map(|(_, _, text)| text.as_str())
    }

    fn exists(&self, entity_type: &str, version: &str) -> bool {
        self.text(entity_type, version).is_some()
    }

    /// See [`resolve_schema_version`].
    pub fn resolve_schema_version(&self, entity_type: &str, version: &str) -> String {
        let Ok(parsed_version) = parse_format_version_str(version) else {
            // If version parsing fails, return original
            return version.to_string();
        };
        let canonical = parsed_version.to_string();

        // Try the exact version first
        if self.exists(entity_type, &canonical) {
            return canonical;
        }

        // Available schema files for this entity type and major version; schema folders are named by the
        // canonical spelling only.
        let mut available_versions: Vec<SemanticVersion> = Vec::new();
        for (folder, entity) in self.files() {
            let Ok(dir_version) = parse_format_version_str(folder) else {
                continue;
            };
            if folder == dir_version.to_string() && dir_version.major == parsed_version.major && entity == entity_type {
                available_versions.push(dir_version);
            }
        }

        let order = |v: &SemanticVersion| (v.minor, v.patch);
        let older = available_versions
            .iter()
            .filter(|v| order(v) < order(&parsed_version))
            .max_by_key(|v| order(v));
        match older.or_else(|| available_versions.iter().min_by_key(|v| order(v))) {
            Some(resolved) => resolved.to_string(),
            // No schemas found for this major version, return original (will cause error)
            None => version.to_string(),
        }
    }

    /// See [`load_schema`].
    pub fn load_schema(&self, entity_type: &str, version: &str) -> Result<Arc<Value>, LoadSchemaError> {
        if UNCHECKED_ENTITY_TYPES.contains(&entity_type) {
            return Ok(unchecked_schema());
        }

        // Resolve version (closest older version when the declared one has no file)
        let resolved_version = self.resolve_schema_version(entity_type, version);
        if self.folder_of(entity_type, &resolved_version).is_none() {
            return Err(LoadSchemaError::FileNotFound(format!(
                "Schema file not found for {entity_type} version {version} (resolved to {resolved_version}): {}",
                get_schema_path(entity_type, &resolved_version)
            )));
        }
        self.composed_schema(entity_type, &resolved_version)
    }

    /// Folder of the store a version names as a path below the schema directory, when it holds the entity type.
    ///
    /// A version that does not parse reaches the loader as written; as a path it still names a folder when it
    /// repeats or trails separators (`0.5.0/`) or steps into a folder and back (`0.4.0/../0.5.0`).
    fn folder_of<'a>(&self, entity_type: &str, version: &'a str) -> Option<&'a str> {
        if version.starts_with('/') {
            return None;
        }
        let mut folder: Option<&str> = None;
        for part in path_parts(version) {
            folder = match (folder, part) {
                (Some(inside), "..") if self.files().any(|(known, _)| known == inside) => None,
                (None, part) if part != ".." => Some(part),
                _ => return None,
            };
        }
        folder.filter(|folder| self.exists(entity_type, folder))
    }

    /// Complete schema of the file at exactly `version`, with its base chain applied.
    pub fn composed_schema(&self, entity_type: &str, version: &str) -> Result<Arc<Value>, LoadSchemaError> {
        let cache_key = format!("{entity_type}-v{version}");
        if let Some(schema) = self.cached(&cache_key) {
            return Ok(schema);
        }

        let schema_path = get_schema_path(entity_type, version);
        let text = self
            .folder_of(entity_type, version)
            .and_then(|folder| self.text(entity_type, folder))
            .ok_or_else(|| {
                LoadSchemaError::FileNotFound(format!("[Errno 2] No such file or directory: '{schema_path}'"))
            })?;
        let raw = read_schema_file(&schema_path, text)?;
        let Value::Map(mut raw) = raw else {
            return Err(LoadSchemaError::Value(format!(
                "{schema_path}: schema must be a JSON object, got {}",
                raw.py_type_name()
            )));
        };
        let schema = match raw.remove(BASE_KEY) {
            None | Some(Value::Null) => Value::Map(raw),
            Some(base_version) => {
                let earlier_base = base_version
                    .as_str()
                    .and_then(|base| Some((version_key(base)?, version_key(version)?, base)))
                    .filter(|(base_key, key, _)| base_key < key);
                let Some((base_key, _, _)) = earlier_base else {
                    return Err(LoadSchemaError::Value(format!(
                        "{schema_path}: '{BASE_KEY}' must name an earlier version, got {}",
                        base_version.py_repr()
                    )));
                };
                let base_version = SemanticVersion::new(base_key.0, base_key.1, base_key.2).to_string();
                if !self.exists(entity_type, &base_version) {
                    return Err(LoadSchemaError::Value(format!(
                        "{schema_path}: base schema {entity_type} {base_version} does not exist"
                    )));
                }
                let base = self.composed_schema(entity_type, &base_version)?;
                merge_patch(Some(&base), &Value::Map(raw))
            }
        };

        let schema = Arc::new(schema);
        if let Ok(mut cache) = self.cache.lock() {
            cache.insert(cache_key, Arc::clone(&schema));
        }
        Ok(schema)
    }

    fn cached(&self, cache_key: &str) -> Option<Arc<Value>> {
        self.cache.lock().ok().and_then(|cache| cache.get(cache_key).cloned())
    }

    /// Clear the schema cache. Useful for testing.
    pub fn clear_cache(&self) {
        if let Ok(mut cache) = self.cache.lock() {
            cache.clear();
        }
    }
}

fn unchecked_schema() -> Arc<Value> {
    static UNCHECKED_SCHEMA: OnceLock<Arc<Value>> = OnceLock::new();
    Arc::clone(UNCHECKED_SCHEMA.get_or_init(|| {
        let mut schema = Map::new();
        schema.insert("type", "object");
        Arc::new(Value::Map(schema))
    }))
}

/// Get the path to a JSON Schema file for the given entity type and version, below the schema directory.
///
/// # Arguments
/// * `entity_type` - Entity type (node, module, system, parameter_set)
/// * `version` - Format version string (e.g., "0.2.0")
pub fn get_schema_path(entity_type: &str, version: &str) -> String {
    let file = format!("{entity_type}.json");
    let folder = path_parts(version).collect::<Vec<&str>>().join("/");
    match (version.starts_with('/'), folder.is_empty()) {
        (true, true) => format!("/{file}"),
        (true, false) => format!("/{folder}/{file}"),
        (false, true) => file,
        (false, false) => format!("{folder}/{file}"),
    }
}

/// Components of a path as `pathlib` keeps them: without empty ones and without `.`.
fn path_parts(path: &str) -> impl Iterator<Item = &str> {
    path.split('/').filter(|part| !part.is_empty() && *part != ".")
}

/// Resolve the schema version a design file of `version` is validated against.
///
/// Version resolution rules:
/// - `version` is read in its canonical spelling (`v0.5.0` and ` 0.5.0 ` name `0.5.0`)
/// - Major version must match exactly
/// - If the exact version exists, use it
/// - Otherwise, use the closest older version (the largest one below `version`)
/// - If every available version is newer, use the oldest one
///
/// Returns the resolved version string that exists, or the original version if none found.
pub fn resolve_schema_version(entity_type: &str, version: &str) -> String {
    SchemaStore::embedded().resolve_schema_version(entity_type, version)
}

/// Load the JSON Schema for the given entity type and version.
///
/// A schema file is either a complete schema or a patch over an earlier version of the same entity type: an
/// object with `"$base": "<version>"` whose other keys are a JSON Merge Patch (RFC 7386) applied to the base
/// schema. Objects merge key by key, any other value replaces the base value, and `null` removes the key.
///
/// # Errors
/// * `FileNotFound` if the schema file doesn't exist
/// * `JsonDecode` if the schema file is invalid JSON
/// * `Value` if a patch names a base that is missing or not earlier than the patch
pub fn load_schema(entity_type: &str, version: &str) -> Result<Arc<Value>, LoadSchemaError> {
    SchemaStore::embedded().load_schema(entity_type, version)
}

fn version_key(version: &str) -> Option<(u64, u64, u64)> {
    parse_format_version_str(version).ok().map(|parsed| parsed.key())
}

fn read_schema_file(schema_path: &str, text: &str) -> Result<Value, LoadSchemaError> {
    json::loads(text)
        .map_err(|error| LoadSchemaError::JsonDecode(format!("Invalid JSON in schema file {schema_path}: {error}")))
}

/// JSON Merge Patch (RFC 7386) of `patch` onto `target`; neither argument is modified.
pub fn merge_patch(target: Option<&Value>, patch: &Value) -> Value {
    let Value::Map(patch) = patch else {
        return patch.clone();
    };
    let mut result = match target {
        Some(Value::Map(target)) => target.clone(),
        _ => Map::new(),
    };
    for (key, value) in patch {
        if value.is_null() {
            result.remove_key(key);
        } else {
            let merged = merge_patch(result.get_key(key), value);
            result.insert(key.clone(), merged);
        }
    }
    Value::Map(result)
}

/// Clear the schema cache. Useful for testing.
pub fn clear_cache() {
    SchemaStore::embedded().clear_cache();
}
