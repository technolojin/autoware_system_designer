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

//! `awsd parameter`: the parameter files of a package, from the defaults its JSON schemas state.
//!
//! Each `<name>.schema.json` of the schema directory gives `<name>.param.yaml`: the `default` of every
//! property below `/**: ros__parameters`, with `$ref` resolved first.

use std::cell::Cell;
use std::process::ExitCode;

use awsd_base::log::{self, Level};
use awsd_base::yaml::{self, DumpOptions, DumperStyle};
use awsd_base::{ospath, pyfmt, Logger, Map, Value};
use indexmap::IndexMap;

use crate::args::Spec;
use crate::pyjson::{self, Json};
use crate::python::{self, PyError};
use crate::system_designer_runner::{self as runner, LOG_FILE_HELP};

static LOGGER: Logger = Logger::new("__main__");

/// Calls of `resolve_refs` inside one another that the Python interpreter allowed a schema.
const RESOLVE_RECURSION_LIMIT: usize = 997;
/// Nesting of a parameter file that the YAML writer of Python reached before the interpreter stopped it.
const DUMP_RECURSION_LIMIT: usize = 330;

pub fn spec() -> Spec {
    Spec {
        command: "parameter",
        about: "Generate config files from JSON schema files",
        positionals: vec![
            ("schema_dir", "Directory containing schema files", true),
            ("output_dir", "Output directory for generated config files", true),
        ],
        rest: None,
        options: vec![
            ("--package-name", "Package name to prefix relative paths with", None),
            ("--log-file", LOG_FILE_HELP, None),
        ],
        flags: vec![],
    }
}

/// `%(asctime)s - %(levelname)s - %(message)s`.
fn format_record(_logger: &str, level: Level, message: &str) -> String {
    format!("{} - {} - {message}", python::asctime(), level.name())
}

fn recursion_error() -> PyError {
    PyError::recursion_error("maximum recursion depth exceeded")
}

/// `urllib.parse.unquote`: each `%XX` is a byte, and the bytes are UTF-8 where they can be.
fn unquote(text: &str) -> String {
    if !text.contains('%') {
        return text.to_string();
    }
    let bytes = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    // Bytes of the escapes of a run of ASCII characters; what is no UTF-8 among them becomes U+FFFD.
    let mut run: Vec<u8> = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if !byte.is_ascii() {
            out.extend_from_slice(String::from_utf8_lossy(&run).as_bytes());
            run.clear();
            out.push(byte);
            index += 1;
            continue;
        }
        let hex = |offset: usize| {
            bytes
                .get(index + offset)
                .and_then(|digit| (*digit as char).to_digit(16))
        };
        match (byte, hex(1), hex(2)) {
            (b'%', Some(high), Some(low)) => {
                run.push((high * 16 + low) as u8);
                index += 3;
            }
            _ => {
                run.push(byte);
                index += 1;
            }
        }
    }
    out.extend_from_slice(String::from_utf8_lossy(&run).as_bytes());
    String::from_utf8_lossy(&out).into_owned()
}

/// Value at a JSON pointer (RFC 6901) of a document; None when there is none.
fn resolve_json_pointer<'a>(document: &'a Json, pointer: &str) -> Option<&'a Json> {
    let mut target = document;
    if pointer.is_empty() {
        return Some(target);
    }
    for token in unquote(pointer).split('/').skip(1) {
        let token = token.replace("~1", "/").replace("~0", "~");
        target = match target {
            Json::Dict(map) => map.get(&token)?,
            Json::List(items) => {
                // The digits of any script, as `int` reads them.
                let digits: Option<Vec<u32>> = token.chars().map(pyfmt::decimal_digit).collect();
                let digits = digits.filter(|digits| !digits.is_empty())?;
                let index = digits.iter().try_fold(0_usize, |index, digit| {
                    index.checked_mul(10)?.checked_add(*digit as usize)
                })?;
                items.get(index)?
            }
            _ => return None,
        };
    }
    Some(target)
}

/// `key in container`.
fn contains(container: &Json, key: &str) -> Result<bool, PyError> {
    match container {
        Json::Dict(map) => Ok(map.contains_key(key)),
        Json::List(items) => Ok(items.iter().any(|item| item.as_str() == Some(key))),
        Json::Str(text) => Ok(text.contains(key)),
        other => Err(PyError::type_error(format!(
            "argument of type '{}' is not iterable",
            other.type_name()
        ))),
    }
}

/// `container[key]` for a key that is a string.
fn getitem<'a>(container: &'a Json, key: &str) -> Result<&'a Json, PyError> {
    match container {
        Json::Dict(map) => map
            .get(key)
            .ok_or_else(|| PyError::new("KeyError", pyfmt::str_repr(key))),
        Json::List(_) => Err(PyError::type_error("list indices must be integers or slices, not str")),
        Json::Str(_) => Err(PyError::type_error("string indices must be integers, not 'str'")),
        other => Err(PyError::type_error(format!(
            "'{}' object is not subscriptable",
            other.type_name()
        ))),
    }
}

/// The mapping whose method `name` the script calls; the `AttributeError` of a value that has no such method.
fn dict_method<'a>(value: &'a Json, name: &str) -> Result<&'a IndexMap<String, Json>, PyError> {
    match value {
        Json::Dict(map) => Ok(map),
        other => Err(PyError::new(
            "AttributeError",
            format!("'{}' object has no attribute '{name}'", other.type_name()),
        )),
    }
}

/// A schema document that references are resolved in: its content, the directory its file references start
/// from, and what tells it from every other document that is read.
struct Document<'a> {
    root: &'a Json,
    base_dir: &'a str,
    identity: String,
}

/// Converts JSON Schema to ROS parameter YAML files.
pub struct SchemaToRosParamConverter {
    schema_path: String,
    output_dir: String,
    package_name: Option<String>,
    /// Documents read so far, for the identity of the next one.
    documents: Cell<usize>,
}

impl SchemaToRosParamConverter {
    pub fn new(schema_path: &str, output_dir: &str, package_name: Option<&str>) -> Self {
        SchemaToRosParamConverter {
            schema_path: ospath::pathlib_str(schema_path),
            output_dir: ospath::pathlib_str(output_dir),
            package_name: package_name.map(String::from),
            documents: Cell::new(0),
        }
    }

    /// Process the schema file and generate the config file; true if successful.
    pub fn process(&self) -> bool {
        match self.convert() {
            Ok(()) => true,
            Err(error) => {
                LOGGER.error(format!("Error processing {}: {error}", self.schema_path));
                false
            }
        }
    }

    fn convert(&self) -> Result<(), PyError> {
        LOGGER.info(format!("Processing schema file: {}", self.schema_path));
        let schema_data = pyjson::loads(&python::read_text(&self.schema_path)?)?;
        let base_dir = python::path_parent(&self.schema_path);
        let document = Document {
            root: &schema_data,
            base_dir: &base_dir,
            identity: self.next_identity(),
        };
        let resolved_schema = self.resolve_refs(&schema_data, &document, &[], 1)?;
        let defaults = self.extract_defaults_from_resolved_schema(&resolved_schema)?;
        self.save_yaml(&defaults)
    }

    /// What stands for a document read into memory: no path of a file is like it.
    fn next_identity(&self) -> String {
        self.documents.set(self.documents.get() + 1);
        format!("document {}", self.documents.get())
    }

    fn unresolved(&self, reference: &str, reason: impl std::fmt::Display) {
        LOGGER.warning(format!(
            "Unresolved $ref '{reference}' in {}: {reason}",
            self.schema_path
        ));
    }

    /// Schema with every `$ref` replaced by its target; keys beside a `$ref` override the target's.
    ///
    /// A `$ref` is `<file>#<JSON pointer>` with either part optional; a file is relative to the schema holding
    /// the reference. A reference that cannot be resolved stays in place.
    fn resolve_refs(
        &self,
        schema_data: &Json,
        document: &Document,
        active_refs: &[(String, String)],
        depth: usize,
    ) -> Result<Json, PyError> {
        if depth > RESOLVE_RECURSION_LIMIT {
            return Err(recursion_error());
        }
        let map = match schema_data {
            Json::List(items) => {
                let resolved: Result<Vec<Json>, PyError> = items
                    .iter()
                    .map(|item| self.resolve_refs(item, document, active_refs, depth + 1))
                    .collect();
                return Ok(Json::List(resolved?));
            }
            Json::Dict(map) => map,
            other => return Ok(other.clone()),
        };
        let Some(reference) = map.get("$ref").and_then(Json::as_str) else {
            let mut resolved = IndexMap::with_capacity(map.len());
            for (key, value) in map {
                resolved.insert(key.clone(), self.resolve_refs(value, document, active_refs, depth + 1)?);
            }
            return Ok(Json::Dict(resolved));
        };

        let (file_part, pointer) = reference.split_once('#').unwrap_or((reference, ""));
        let external: Json;
        let external_dir: String;
        let mut target_document = Document {
            root: document.root,
            base_dir: document.base_dir,
            identity: document.identity.clone(),
        };
        let mut document_key = document.identity.clone();
        if !file_part.is_empty() {
            let external_path = python::joinpath(document.base_dir, file_part);
            let loaded = python::read_text(&external_path).and_then(|text| pyjson::loads(&text));
            external = match loaded {
                Ok(loaded) => loaded,
                Err(error) if error.is_os_error() || error.is_value_error() => {
                    self.unresolved(reference, error);
                    return Ok(schema_data.clone());
                }
                Err(error) => return Err(error),
            };
            external_dir = python::path_parent(&external_path);
            document_key = python::path_resolve(&external_path);
            target_document = Document {
                root: &external,
                base_dir: &external_dir,
                identity: self.next_identity(),
            };
        }

        let ref_key = (document_key, pointer.to_string());
        if active_refs.contains(&ref_key) {
            self.unresolved(reference, "it refers to itself");
            return Ok(schema_data.clone());
        }
        let Some(target) = resolve_json_pointer(target_document.root, pointer) else {
            self.unresolved(reference, "no such location");
            return Ok(schema_data.clone());
        };

        let mut active = active_refs.to_vec();
        active.push(ref_key);
        let resolved = self.resolve_refs(target, &target_document, &active, depth + 1)?;
        let Json::Dict(mut resolved) = resolved else {
            return Ok(resolved);
        };
        for (key, value) in map {
            if key != "$ref" {
                resolved.insert(key.clone(), self.resolve_refs(value, document, active_refs, depth + 1)?);
            }
        }
        Ok(Json::Dict(resolved))
    }

    /// Extract default values from a resolved schema.
    fn extract_defaults_from_resolved_schema(&self, resolved_schema: &Json) -> Result<Value, PyError> {
        let mut param_defaults = Value::Map(Map::new());
        // Navigate to the ros__parameters section
        if contains(resolved_schema, "properties")? && contains(getitem(resolved_schema, "properties")?, "/**")? {
            let root_props = getitem(getitem(resolved_schema, "properties")?, "/**")?;
            if contains(root_props, "properties")? && contains(getitem(root_props, "properties")?, "ros__parameters")? {
                let ros_params = getitem(getitem(root_props, "properties")?, "ros__parameters")?;
                param_defaults = Value::Map(self.extract_defaults_from_properties(ros_params)?);
            }
        }
        let mut ros_parameters = Map::new();
        ros_parameters.insert("ros__parameters", param_defaults);
        let mut defaults = Map::new();
        defaults.insert("/**", Value::Map(ros_parameters));
        Ok(Value::Map(defaults))
    }

    /// Extract default values from properties schema.
    fn extract_defaults_from_properties(&self, properties_schema: &Json) -> Result<Map, PyError> {
        let mut defaults = Map::new();
        if contains(properties_schema, "properties")? {
            for (prop_name, prop_data) in dict_method(getitem(properties_schema, "properties")?, "items")? {
                if contains(prop_data, "default")? {
                    let default_value = self.process_default_value_path(getitem(prop_data, "default")?);
                    let default_value = default_value.to_value().map_err(|digits| {
                        PyError::value_error(format!(
                            "default of '{prop_name}' is an integer outside 64 bits: {digits}"
                        ))
                    })?;
                    defaults.insert(prop_name.as_str(), default_value);
                } else if dict_method(prop_data, "get")?.get("type").and_then(Json::as_str) == Some("object")
                    && contains(prop_data, "properties")?
                {
                    let nested_defaults = self.extract_defaults_from_properties(prop_data)?;
                    if !nested_defaults.is_empty() {
                        defaults.insert(prop_name.as_str(), Value::Map(nested_defaults));
                    }
                }
            }
        }
        Ok(defaults)
    }

    /// Process string default values that might need package path prefixing.
    fn process_default_value_path(&self, value: &Json) -> Json {
        const FILE_SUFFIXES: [&str; 5] = [".yaml", ".json", ".pcd", ".onnx", ".xml"];
        if let (Json::Str(text), Some(package_name)) = (value, self.package_name.as_deref()) {
            if !package_name.is_empty()
                && !text.starts_with('/')
                && !text.starts_with("$(")
                && (text.contains('/') || FILE_SUFFIXES.iter().any(|suffix| text.ends_with(suffix)))
            {
                return Json::Str(format!("$(find-pkg-share {package_name})/{text}"));
            }
        }
        value.clone()
    }

    /// Save the data to a YAML file.
    fn save_yaml(&self, data: &Value) -> Result<(), PyError> {
        let mut schema_filename = python::path_stem(&self.schema_path);
        // Remove .schema from the filename if present (e.g. name.schema -> name)
        if let Some(stripped) = schema_filename.strip_suffix(".schema") {
            schema_filename = stripped.to_string();
        }
        let output_path = python::joinpath(&self.output_dir, &format!("{schema_filename}.param.yaml"));
        python::mkdir_parents(&python::path_parent(&output_path))?;

        // The file was opened before its content was made, so a content that cannot be made leaves it empty.
        let text = if nests_deeper_than(data, DUMP_RECURSION_LIMIT) {
            Err(recursion_error())
        } else {
            let options = DumpOptions {
                sort_keys: false,
                default_flow_style: false,
                width: 80,
            };
            let style = DumperStyle {
                flow_sequences: true,
                blank_line_at_top_level: true,
                ..DumperStyle::default()
            };
            Ok(yaml::dump_styled(data, &options, &style))
        };
        let content = text.as_deref().unwrap_or_default();
        std::fs::write(&output_path, content).map_err(|error| python::os_error(&error, &output_path))?;
        text?;
        LOGGER.info(format!("Generated config file: {output_path}"));
        Ok(())
    }
}

/// True when a value, a key or a collection lies more than `limit` collections deep, the root counted.
fn nests_deeper_than(value: &Value, limit: usize) -> bool {
    if limit == 0 {
        return true;
    }
    match value {
        Value::List(items) => items.iter().any(|item| nests_deeper_than(item, limit - 1)),
        Value::Map(map) => map
            .iter()
            .any(|(key, item)| nests_deeper_than(key, limit - 1) || nests_deeper_than(item, limit - 1)),
        _ => false,
    }
}

/// Files of a directory whose name ends in `.schema.json`, in the order the directory lists them.
fn glob_schema_files(schema_dir: &str) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(schema_dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".schema.json"))
        .map(|name| python::joinpath(schema_dir, &name))
        .collect()
}

fn main(schema_dir: &str, output_dir: &str, package_name: Option<&str>) -> i32 {
    let schema_dir = ospath::pathlib_str(schema_dir);
    let output_dir = ospath::pathlib_str(output_dir);

    if !ospath::exists(&schema_dir) {
        LOGGER.error(format!("Schema directory does not exist: {schema_dir}"));
        return 1;
    }

    let schema_files = glob_schema_files(&schema_dir);

    if schema_files.is_empty() {
        LOGGER.error(format!("No schema files found in: {schema_dir}"));
        return 1;
    }

    LOGGER.info(format!("Found {} schema file(s)", schema_files.len()));
    if let Some(package_name) = package_name.filter(|name| !name.is_empty()) {
        LOGGER.info(format!("Using package name: {package_name}"));
    }

    let mut success_count = 0;
    for schema_file in &schema_files {
        let converter = SchemaToRosParamConverter::new(schema_file, &output_dir, package_name);
        if converter.process() {
            success_count += 1;
        }
    }

    LOGGER.info(format!(
        "Successfully processed {success_count}/{} schema files",
        schema_files.len()
    ));

    i32::from(success_count != schema_files.len())
}

pub fn run(arguments: &[String]) -> ExitCode {
    runner::run_command(arguments, |arguments, _| {
        log::configure(Level::Info, Level::Warning);
        log::set_formatter(format_record);
        let args = spec().parse(arguments)?;

        let schema_dir = args.positional("schema_dir").to_string();
        let output_dir = args.positional("output_dir").to_string();
        let package_name = args.option("--package-name").map(String::from);
        let work = move || main(&schema_dir, &output_dir, package_name.as_deref());
        // A schema nested thousands deep is read and resolved on the stack, up to the depth Python reached.
        Ok(match std::thread::Builder::new().stack_size(1 << 28).spawn(work) {
            Ok(thread) => thread.join().unwrap_or(1),
            Err(_) => main(
                args.positional("schema_dir"),
                args.positional("output_dir"),
                args.option("--package-name"),
            ),
        })
    })
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use awsd_base::log::Record;
    use awsd_base::yaml::Flavor;

    use super::*;

    /// A directory of its own for one test, removed with this value.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("awsd-parameter-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            TempDir(path)
        }

        fn path(&self, relative: &str) -> String {
            self.0.join(relative).to_string_lossy().into_owned()
        }

        fn write(&self, relative: &str, text: &str) {
            let path = self.0.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A schema whose `ros__parameters` have the given properties, with more members of the root after them.
    fn schema(properties: &str, extra: &str) -> String {
        let extra = if extra.is_empty() {
            String::new()
        } else {
            format!(", {extra}")
        };
        format!(
            "{{\"properties\": {{\"/**\": {{\"properties\": {{\"ros__parameters\": {{\"type\": \"object\", \
             \"properties\": {properties}}}}}}}}}{extra}}}"
        )
    }

    /// The `ros__parameters` of the file generated from a schema, with the records of the conversion.
    fn generate_named(tmp: &TempDir, schema: &str, name: &str) -> (Value, Vec<Record>) {
        tmp.write(&format!("schema/{name}"), schema);
        let converter = SchemaToRosParamConverter::new(
            &tmp.path(&format!("schema/{name}")),
            &tmp.path("config"),
            Some("probe_pkg"),
        );
        let (done, records) = log::capture(|| converter.process());
        assert!(done, "{records:?}");
        let output = tmp.path(&format!(
            "config/{}.param.yaml",
            name.strip_suffix(".schema.json").unwrap()
        ));
        let loaded = yaml::load(&std::fs::read_to_string(output).unwrap(), Flavor::Safe).unwrap();
        (
            loaded.get("/**").unwrap().get("ros__parameters").unwrap().clone(),
            records,
        )
    }

    fn generate(tmp: &TempDir, schema: &str) -> (Value, Vec<Record>) {
        generate_named(tmp, schema, "probe.schema.json")
    }

    fn expected(flow: &str) -> Value {
        yaml::load(flow, Flavor::Safe).unwrap()
    }

    fn warnings(records: &[Record]) -> Vec<&str> {
        records
            .iter()
            .filter(|r| r.level >= Level::Warning)
            .map(|r| r.message.as_str())
            .collect()
    }

    #[test]
    fn refs_resolve_under_definitions_and_defs() {
        let tmp = TempDir::new("defs");
        let schema = schema(
            r##"{"old": {"$ref": "#/definitions/gain"}, "new": {"$ref": "#/$defs/limits/properties/upper"}}"##,
            r#""definitions": {"gain": {"type": "number", "default": 0.5}}, "$defs": {"limits": {"type": "object",
                "properties": {"upper": {"type": "integer", "default": 3}}}}"#,
        );
        assert_eq!(generate(&tmp, &schema).0, expected("{old: 0.5, new: 3}"));
    }

    #[test]
    fn ref_to_an_object_yields_nested_defaults() {
        let tmp = TempDir::new("object");
        let schema = schema(
            r##"{"filter": {"$ref": "#/$defs/filter"}}"##,
            r#""$defs": {"filter": {"type": "object", "properties": {"rate": {"type": "number", "default": 10.0}}}}"#,
        );
        assert_eq!(generate(&tmp, &schema).0, expected("{filter: {rate: 10.0}}"));
    }

    #[test]
    fn keys_beside_a_ref_override_the_target() {
        let tmp = TempDir::new("override");
        let schema = schema(
            r##"{"gain": {"$ref": "#/$defs/gain", "default": 2.0}}"##,
            r#""$defs": {"gain": {"type": "number", "default": 0.5}}"#,
        );
        assert_eq!(generate(&tmp, &schema).0, expected("{gain: 2.0}"));
    }

    #[test]
    fn ref_into_another_file() {
        let tmp = TempDir::new("file");
        tmp.write(
            "schema/common.json",
            r##"{"$defs": {"a/b": {"type": "string", "default": "frame"}, "inner": {"$ref": "#/$defs/a~1b"}}}"##,
        );
        let schema = schema(
            r##"{"direct": {"$ref": "common.json#/$defs/a~1b"}, "chained": {"$ref": "common.json#/$defs/inner"}}"##,
            "",
        );
        assert_eq!(generate(&tmp, &schema).0, expected("{direct: frame, chained: frame}"));
    }

    #[test]
    fn unresolved_ref_is_warned() {
        let tmp = TempDir::new("unresolved");
        let schema = schema(
            r##"{"gain": {"$ref": "#/$defs/missing"}, "kept": {"type": "integer", "default": 1}}"##,
            "",
        );
        let (parameters, records) = generate(&tmp, &schema);
        assert_eq!(parameters, expected("{kept: 1}"));
        let warnings = warnings(&records);
        assert!(
            warnings.len() == 1 && warnings[0].contains("#/$defs/missing"),
            "{warnings:?}"
        );
        let schema_path = tmp.path("schema/probe.schema.json");
        assert_eq!(
            warnings[0],
            format!("Unresolved $ref '#/$defs/missing' in {schema_path}: no such location")
        );
    }

    #[test]
    fn self_reference_is_warned() {
        let tmp = TempDir::new("self");
        let schema = schema(
            r##"{"loop": {"$ref": "#/$defs/loop"}}"##,
            r##""$defs": {"loop": {"$ref": "#/$defs/loop"}}"##,
        );
        let (parameters, records) = generate(&tmp, &schema);
        assert_eq!(parameters, expected("{}"));
        assert!(warnings(&records)
            .iter()
            .any(|message| message.contains("refers to itself")));
    }

    #[test]
    fn reference_loop_through_a_subdirectory_file_is_warned() {
        let tmp = TempDir::new("loop");
        tmp.write(
            "schema/sub/a.json",
            r##"{"definitions": {"a": {"$ref": "../sub/a.json#/definitions/a"}}}"##,
        );
        let schema = schema(r##"{"loop": {"$ref": "sub/a.json#/definitions/a"}}"##, "");
        let (parameters, records) = generate(&tmp, &schema);
        assert_eq!(parameters, expected("{}"));
        assert!(warnings(&records)
            .iter()
            .any(|message| message.contains("refers to itself")));
    }

    #[test]
    fn array_default_is_written() {
        let tmp = TempDir::new("array");
        let schema = schema(r#"{"scales": {"type": "array", "default": [1.0, 2.5]}}"#, "");
        assert_eq!(generate(&tmp, &schema).0, expected("{scales: [1.0, 2.5]}"));
        let text = std::fs::read_to_string(tmp.path("config/probe.param.yaml")).unwrap();
        assert_eq!(text, "/**:\n  ros__parameters:\n    scales: [1.0, 2.5]\n");
    }

    #[test]
    fn output_name_drops_only_the_schema_suffix() {
        let tmp = TempDir::new("name");
        let schema = schema(r#"{"gain": {"type": "number", "default": 0.5}}"#, "");
        assert_eq!(
            generate_named(&tmp, &schema, "probe.front.schema.json").0,
            expected("{gain: 0.5}")
        );
        assert!(Path::new(&tmp.path("config/probe.front.param.yaml")).exists());
    }

    #[test]
    fn cmake_names_the_output_like_the_script() {
        let cmake = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../cmake/autoware_system_designer_parameter.cmake");
        let text = std::fs::read_to_string(cmake).unwrap();
        assert!(!text.contains("NAME_WE"));
        assert!(text.contains(r#"string(REGEX REPLACE "\\.schema\\.json$" "" SCHEMA_NAME "${SCHEMA_NAME}")"#));
    }

    #[test]
    fn relative_file_defaults_get_the_package_prefix() {
        let tmp = TempDir::new("prefix");
        let schema = schema(
            r#"{"model": {"default": "data/model.onnx"}, "map": {"default": "map.pcd"}, "abs": {"default": "/x.yaml"},
                "found": {"default": "$(find-pkg-share other)/a.yaml"}, "plain": {"default": "base_link"}}"#,
            "",
        );
        let text = "{model: $(find-pkg-share probe_pkg)/data/model.onnx, map: $(find-pkg-share probe_pkg)/map.pcd, \
                    abs: /x.yaml, found: $(find-pkg-share other)/a.yaml, plain: base_link}";
        assert_eq!(generate(&tmp, &schema).0, expected(text));
    }

    #[test]
    fn errors_have_the_text_of_python() {
        let tmp = TempDir::new("errors");
        let failure = |name: &str, text: &str| -> String {
            tmp.write(&format!("schema/{name}"), text);
            let path = tmp.path(&format!("schema/{name}"));
            let converter = SchemaToRosParamConverter::new(&path, &tmp.path("config"), None);
            let (done, records) = log::capture(|| converter.process());
            assert!(!done);
            let message = records.last().unwrap().message.clone();
            message
                .strip_prefix(&format!("Error processing {path}: "))
                .unwrap()
                .to_string()
        };
        assert_eq!(
            failure("a.schema.json", "{\"a\": }"),
            "Expecting value: line 1 column 7 (char 6)"
        );
        assert_eq!(failure("b.schema.json", "3"), "argument of type 'int' is not iterable");
        assert_eq!(
            failure("c.schema.json", "{\"properties\": [\"/**\"]}"),
            "list indices must be integers or slices, not str"
        );
        let properties = r#"{"p": ["x"]}"#;
        assert_eq!(
            failure("d.schema.json", &schema(properties, "")),
            "'list' object has no attribute 'get'"
        );
        assert_eq!(
            failure("e.schema.json", &schema("[1]", "")),
            "'list' object has no attribute 'items'"
        );
        assert_eq!(
            failure("f.schema.json", &schema(r#"{"p": "the default"}"#, "")),
            "string indices must be integers, not 'str'"
        );
        let missing = SchemaToRosParamConverter::new(&tmp.path("schema/none.schema.json"), &tmp.path("config"), None);
        let (done, records) = log::capture(|| missing.process());
        assert!(!done);
        let path = tmp.path("schema/none.schema.json");
        assert_eq!(
            records.last().unwrap().message,
            format!("Error processing {path}: [Errno 2] No such file or directory: '{path}'")
        );
    }

    #[test]
    fn pointer_tokens() {
        let document = pyjson::loads(r#"{"a/b": {"m~n": [10, {"x y": 1}]}, "": 5, "é": 6}"#).unwrap();
        let at = |pointer: &str| resolve_json_pointer(&document, pointer).cloned();
        assert_eq!(at(""), Some(document.clone()));
        assert_eq!(at("/a~1b/m~0n/0"), Some(Json::Int(10)));
        assert_eq!(at("/a~1b/m~0n/1/x%20y"), Some(Json::Int(1)));
        assert_eq!(
            at("/a~1b/m~0n/01"),
            Some(Json::Dict([("x y".to_string(), Json::Int(1))].into_iter().collect()))
        );
        // An escaped slash is a slash before the pointer is split.
        assert_eq!(at("/a%2Fb/m~0n/0"), None);
        assert_eq!(at("/"), Some(Json::Int(5)));
        assert_eq!(at("/%C3%A9"), Some(Json::Int(6)));
        assert_eq!(at("/a~1b/m~0n/2"), None);
        assert_eq!(at("/a~1b/m~0n/-1"), None);
        assert_eq!(at("/a~1b/m~0n/x"), None);
        assert_eq!(at("//x"), None);
        // What precedes the first slash is not looked at.
        assert_eq!(at("anything/"), Some(Json::Int(5)));
        assert_eq!(unquote("%zz%4%41%e3%81%82%ff"), "%zz%4A\u{3042}\u{fffd}");
    }

    #[test]
    fn nesting_python_cannot_follow_is_an_error() {
        let work = || {
            let tmp = TempDir::new("deep");
            let outcome = |name: &str, text: &str| -> (bool, String, Option<u64>) {
                tmp.write(&format!("schema/{name}.schema.json"), text);
                let path = tmp.path(&format!("schema/{name}.schema.json"));
                let converter = SchemaToRosParamConverter::new(&path, &tmp.path("config"), None);
                let (done, records) = log::capture(|| converter.process());
                let size = std::fs::metadata(tmp.path(&format!("config/{name}.param.yaml")))
                    .ok()
                    .map(|m| m.len());
                (
                    done,
                    records.last().unwrap().message.rsplit(": ").next().unwrap().to_string(),
                    size,
                )
            };
            let lists = |depth: usize| format!("{}{}", "[".repeat(depth), "]".repeat(depth));
            assert!(outcome("a", &lists(997)).0);
            assert_eq!(
                outcome("b", &lists(998)),
                (false, "maximum recursion depth exceeded".to_string(), None)
            );
            let message = "maximum recursion depth exceeded while decoding a JSON array from a unicode string";
            assert_eq!(outcome("c", &lists(9998)), (false, message.to_string(), None));
            let default = |depth: usize| schema(&format!("{{\"p\": {{\"default\": {}}}}}", lists(depth)), "");
            assert!(outcome("d", &default(327)).0);
            // The file is there and empty: it was opened before its content could not be made.
            assert_eq!(
                outcome("e", &default(328)),
                (false, "maximum recursion depth exceeded".to_string(), Some(0))
            );
        };
        std::thread::Builder::new()
            .stack_size(1 << 28)
            .spawn(work)
            .unwrap()
            .join()
            .unwrap();
    }
}
