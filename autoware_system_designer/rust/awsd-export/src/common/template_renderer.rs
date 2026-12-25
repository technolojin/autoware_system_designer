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

//! Template rendering for the generators: the Jinja templates of the Python package, rendered as Jinja2 does.
//!
//! The templates are written for Jinja2 and read by `minijinja`. What the two engines do differently is closed
//! here: a value prints as Python's `str()` prints it, markup is escaped as `markupsafe` escapes it, a mapping
//! keeps the order of its keys, and the filters the templates use follow the Jinja2 ones.

use std::fmt;
use std::sync::{Arc, OnceLock};

use indexmap::IndexMap;
use minijinja::value::{Enumerator, Kwargs, Object, ObjectRepr, Value as TemplateValue, ValueKind};
use minijinja::{AutoEscape, Environment, Error as TemplateError, ErrorKind as TemplateErrorKind, Output, State};

use awsd_base::common::naming::GLOBAL_PARAMETER_LOADER_PACKAGE;
use awsd_base::common::parameter_types::{
    escape_launch_substitutions, is_launch_text, scalar_text, to_launch_arg_attr, to_launch_param_attr,
    to_set_parameter_attr, typed_parameter_value,
};
use awsd_base::json::{self, JsonStyle};
use awsd_base::yaml::{self, DumpOptions};
use awsd_base::{ospath, pyfmt, Error, Map, Result, Value};

use super::files;

/// Templates bundled with the package, by name: the template search path.
const TEMPLATES: [(&str, &str); 6] = [
    (
        "parameter_set.yaml.jinja2",
        include_str!("../../../../autoware_system_designer/generator/templates/parameter_set.yaml.jinja2"),
    ),
    (
        "compute_unit_launcher.xml.jinja2",
        include_str!(
            "../../../../autoware_system_designer/generator/ros2_launcher/templates/compute_unit_launcher.xml.jinja2"
        ),
    ),
    (
        "deployment_variant_wrapper.launch.xml.jinja2",
        include_str!(
            "../../../../autoware_system_designer/generator/ros2_launcher/templates/\
             deployment_variant_wrapper.launch.xml.jinja2"
        ),
    ),
    (
        "launch_nodes.xml.jinja2",
        include_str!("../../../../autoware_system_designer/generator/ros2_launcher/templates/launch_nodes.xml.jinja2"),
    ),
    (
        "node_launcher.xml.jinja2",
        include_str!("../../../../autoware_system_designer/generator/ros2_launcher/templates/node_launcher.xml.jinja2"),
    ),
    (
        "subsystem_launcher.xml.jinja2",
        include_str!(
            "../../../../autoware_system_designer/generator/ros2_launcher/templates/subsystem_launcher.xml.jinja2"
        ),
    ),
];

/// The `None` of the context: false, printed as `None`, and nothing a loop can run over.
#[derive(Debug)]
struct PyNone;

impl Object for PyNone {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        ObjectRepr::Plain
    }

    fn is_true(self: &Arc<Self>) -> bool {
        false
    }

    fn render(self: &Arc<Self>, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("None")
    }
}

/// Whether a value is `None`: the one of the context or the one a template writes.
fn is_none(value: &TemplateValue) -> bool {
    value.is_none() || value.downcast_object_ref::<PyNone>().is_some()
}

/// A list of the context: a sequence that prints as Python prints a list.
#[derive(Debug)]
struct PyList(Vec<TemplateValue>);

impl Object for PyList {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        ObjectRepr::Seq
    }

    fn get_value(self: &Arc<Self>, key: &TemplateValue) -> Option<TemplateValue> {
        let index = i64::try_from(key.clone()).ok()?;
        // A negative index counts from the end.
        let index = if index < 0 { index + self.0.len() as i64 } else { index };
        usize::try_from(index).ok().and_then(|index| self.0.get(index).cloned())
    }

    fn enumerate(self: &Arc<Self>) -> Enumerator {
        Enumerator::Seq(self.0.len())
    }

    fn render(self: &Arc<Self>, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let items: Option<Vec<Value>> = self.0.iter().map(|item| from_template(item).ok()).collect();
        match items {
            Some(items) => f.write_str(&Value::List(items).py_repr()),
            None => write!(f, "{:?}", self.0),
        }
    }
}

/// A mapping of the context: its keys keep their order, and it prints as Python prints a dict.
#[derive(Debug)]
struct PyDict(IndexMap<Value, TemplateValue>);

impl PyDict {
    fn pairs(&self) -> Vec<TemplateValue> {
        self.0
            .iter()
            .map(|(key, value)| TemplateValue::from(vec![to_template(key), value.clone()]))
            .collect()
    }
}

impl Object for PyDict {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        ObjectRepr::Map
    }

    fn get_value(self: &Arc<Self>, key: &TemplateValue) -> Option<TemplateValue> {
        let key = from_template(key).ok()?;
        self.0.get(&key).cloned()
    }

    fn enumerate(self: &Arc<Self>) -> Enumerator {
        Enumerator::Values(self.0.keys().map(to_template).collect())
    }

    fn enumerator_len(self: &Arc<Self>) -> Option<usize> {
        Some(self.0.len())
    }

    /// The methods of a Python dict a template may call.
    fn call_method(
        self: &Arc<Self>,
        _state: &State<'_, '_>,
        method: &str,
        args: &[TemplateValue],
    ) -> std::result::Result<TemplateValue, TemplateError> {
        match (method, args) {
            ("items", []) => Ok(TemplateValue::from(self.pairs())),
            ("keys", []) => Ok(TemplateValue::from(self.0.keys().map(to_template).collect::<Vec<_>>())),
            ("values", []) => Ok(TemplateValue::from(self.0.values().cloned().collect::<Vec<_>>())),
            ("get", [key]) | ("get", [key, _]) => {
                let found = from_template(key).ok().and_then(|key| self.0.get(&key).cloned());
                Ok(found.unwrap_or_else(|| args.get(1).cloned().unwrap_or_else(|| to_template(&Value::Null))))
            }
            _ => Err(TemplateError::from(TemplateErrorKind::UnknownMethod)),
        }
    }

    fn render(self: &Arc<Self>, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match from_template(&TemplateValue::from_dyn_object(self.clone())) {
            Ok(value) => f.write_str(&value.py_repr()),
            Err(_) => write!(f, "{:?}", self.0),
        }
    }
}

/// A value of the context as the template engine holds it.
fn to_template(value: &Value) -> TemplateValue {
    match value {
        Value::Null => TemplateValue::from_object(PyNone),
        Value::Bool(flag) => TemplateValue::from(*flag),
        Value::Int(number) => TemplateValue::from(*number),
        Value::Float(number) => TemplateValue::from(*number),
        Value::Str(text) => TemplateValue::from(text.as_str()),
        Value::List(items) => TemplateValue::from_object(PyList(items.iter().map(to_template).collect())),
        Value::Map(map) => TemplateValue::from_object(PyDict(
            map.iter().map(|(key, item)| (key.clone(), to_template(item))).collect(),
        )),
    }
}

fn invalid(detail: impl Into<String>) -> TemplateError {
    TemplateError::new(TemplateErrorKind::InvalidOperation, detail.into())
}

/// A value of the template engine as the functions of the builder take it.
fn from_template(value: &TemplateValue) -> std::result::Result<Value, TemplateError> {
    if let Some(list) = value.downcast_object_ref::<PyList>() {
        return Ok(Value::List(
            list.0
                .iter()
                .map(from_template)
                .collect::<std::result::Result<_, _>>()?,
        ));
    }
    if let Some(dict) = value.downcast_object_ref::<PyDict>() {
        let mut map = Map::new();
        for (key, item) in &dict.0 {
            map.insert(key.clone(), from_template(item)?);
        }
        return Ok(Value::Map(map));
    }
    if is_none(value) {
        return Ok(Value::Null);
    }
    match value.kind() {
        ValueKind::Bool => Ok(Value::Bool(value.is_true())),
        ValueKind::Number if value.is_integer() => i64::try_from(value.clone())
            .map(Value::Int)
            .map_err(|_| invalid("integer outside 64 bits")),
        ValueKind::Number => f64::try_from(value.clone())
            .map(Value::Float)
            .map_err(|_| invalid("number is no float")),
        ValueKind::String => Ok(Value::Str(value.as_str().unwrap_or_default().to_string())),
        ValueKind::Seq | ValueKind::Iterable => Ok(Value::List(
            value
                .try_iter()?
                .map(|item| from_template(&item))
                .collect::<std::result::Result<_, _>>()?,
        )),
        ValueKind::Map => {
            let mut map = Map::new();
            for key in value.try_iter()? {
                let item = value.get_item(&key)?;
                map.insert(from_template(&key)?, from_template(&item)?);
            }
            Ok(Value::Map(map))
        }
        ValueKind::Undefined => Err(TemplateError::new(
            TemplateErrorKind::UndefinedError,
            "value is undefined",
        )),
        other => Err(invalid(format!("a {other} is no value of a design"))),
    }
}

/// `str(value)` of a value of the template engine; an undefined value is empty.
fn py_str(value: &TemplateValue) -> String {
    if let Some(text) = value.as_str() {
        return text.to_string();
    }
    match value.kind() {
        ValueKind::Undefined => String::new(),
        // An integer outside 64 bits prints its digits, as Python does.
        ValueKind::Number if value.is_integer() => value.to_string(),
        _ => match from_template(value) {
            Ok(value) => value.py_str(),
            Err(_) => value.to_string(),
        },
    }
}

/// `markupsafe.escape` of a text.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '>' => out.push_str("&gt;"),
            '<' => out.push_str("&lt;"),
            '\'' => out.push_str("&#39;"),
            '"' => out.push_str("&#34;"),
            other => out.push(other),
        }
    }
    out
}

/// Text of a value, marked safe when the value it was made from is.
fn like(source: &TemplateValue, text: String) -> TemplateValue {
    if source.is_safe() {
        TemplateValue::from_safe_string(text)
    } else {
        TemplateValue::from(text)
    }
}

/// Writes an interpolated value: Python's `str()` of it, escaped in a markup template unless it is safe.
fn format_value(out: &mut Output, state: &State, value: &TemplateValue) -> std::result::Result<(), TemplateError> {
    let text = py_str(value);
    let written = if value.is_safe() || matches!(state.auto_escape(), AutoEscape::None) {
        out.write_str(&text)
    } else {
        out.write_str(&escape(&text))
    };
    written.map_err(|_| TemplateError::new(TemplateErrorKind::WriteFailure, "formatting failed"))
}

/// Markup templates escape every interpolated value; the others escape nothing.
fn auto_escape(name: &str) -> AutoEscape {
    let name = name.to_lowercase();
    if name.ends_with(".html.jinja2") || name.ends_with(".xml.jinja2") {
        AutoEscape::Html
    } else {
        AutoEscape::None
    }
}

/// `str.splitlines()`.
fn splitlines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut characters = text.char_indices().peekable();
    while let Some((index, character)) = characters.next() {
        let boundary = matches!(
            character,
            '\n' | '\r' | '\x0b' | '\x0c' | '\x1c' | '\x1d' | '\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}'
        );
        if !boundary {
            continue;
        }
        lines.push(&text[start..index]);
        let mut end = index + character.len_utf8();
        if character == '\r' {
            if let Some((next, '\n')) = characters.peek().copied() {
                characters.next();
                end = next + 1;
            }
        }
        start = end;
    }
    if start < text.len() {
        lines.push(&text[start..]);
    }
    lines
}

/// `str.strip(chars)`.
fn strip<'a>(text: &'a str, chars: Option<&str>) -> &'a str {
    match chars {
        Some(chars) => text.trim_matches(|character| chars.contains(character)),
        None => pyfmt::strip(text),
    }
}

/// The mapping a filter or a function of the templates takes.
fn mapping(value: &TemplateValue) -> std::result::Result<Map, TemplateError> {
    match from_template(value)? {
        Value::Map(map) => Ok(map),
        other => Err(invalid(format!(
            "'{}' object has no attribute 'get'",
            other.py_type_name()
        ))),
    }
}

/// `param["value"]`.
fn value_of(param: &Map) -> std::result::Result<&Value, TemplateError> {
    param.get("value").ok_or_else(|| invalid("'value'"))
}

/// The declared type of a parameter; a type that is no text is no type any function knows.
fn type_of(param: &Map) -> Option<&str> {
    param.get_str("type")
}

/// Namespace that a launcher pushes around an included launch file, or None for no push.
///
/// None (a subsystem: the enclosing groups give it), the root and the global parameter loader, whose
/// SetParameter actions must reach the nodes launched after it, get no push.
pub fn launch_file_namespace(node: &Value) -> Option<&Value> {
    let namespace = node.get("namespace")?;
    let no_push = match namespace {
        Value::Null => true,
        Value::Str(text) => text.is_empty() || text == "/",
        _ => false,
    };
    if no_push || node.get_str("package") == Some(GLOBAL_PARAMETER_LOADER_PACKAGE) {
        return None;
    }
    Some(namespace)
}

/// Whether a launcher keeps an included launch file in a group of its own.
///
/// The group holds the arguments of the include and the parameters it sets; the global parameter loader has
/// none, as its parameters are for the nodes launched after it.
pub fn launch_file_scoped(node: &Value) -> bool {
    node.get_str("package") != Some(GLOBAL_PARAMETER_LOADER_PACKAGE)
}

/// Single-line YAML text of a parameter value that reads back as the value of its type.
fn yaml_param_value(param: &Map) -> std::result::Result<String, TemplateError> {
    let value = typed_parameter_value(value_of(param)?, type_of(param));
    if matches!(value, Value::Bool(_) | Value::Int(_) | Value::Float(_)) {
        return Ok(scalar_text(&value));
    }
    // Text holding a line break is written as a JSON string, which YAML reads on one line.
    let holds_line_break = |item: &Value| matches!(item, Value::Str(text) if text.contains('\n'));
    let multiline = match &value {
        Value::List(items) => items.iter().any(holds_line_break),
        other => holds_line_break(other),
    };
    if multiline {
        return Ok(json::dumps(&value, JsonStyle::Default));
    }
    // A one-element flow sequence keeps the scalar on one line without a document end marker.
    let options = DumpOptions {
        default_flow_style: true,
        width: 1_000_000_000,
        ..DumpOptions::default()
    };
    let dumped = yaml::dump(&Value::List(vec![value]), &options);
    let stripped = pyfmt::strip(&dumped);
    let mut characters = stripped.chars();
    characters.next();
    characters.next_back();
    Ok(characters.as_str().to_string())
}

/// The `value` attribute of a launch XML `<param>`, with `type="str"` where the value needs it.
fn launch_param_value(param: &Map) -> std::result::Result<String, TemplateError> {
    let data_type = type_of(param);
    let value = value_of(param)?;
    let mut text = to_launch_param_attr(value, data_type);
    if !param.get("allow_substs").map_or(true, Value::truthy) {
        text = escape_launch_substitutions(&text);
    }
    let mut attrs = format!("value=\"{}\"", escape(&text));
    if is_launch_text(value, data_type) {
        attrs.push_str(" type=\"str\"");
    }
    Ok(attrs)
}

/// Jinja2's `default` filter: the default for an undefined value, with `boolean` also for a false one.
fn filter_default(
    value: TemplateValue,
    default_value: Option<TemplateValue>,
    boolean: Option<bool>,
    kwargs: Kwargs,
) -> std::result::Result<TemplateValue, TemplateError> {
    let default_value = match default_value {
        Some(given) => given,
        None => kwargs
            .get::<Option<TemplateValue>>("default_value")?
            .unwrap_or_else(|| TemplateValue::from("")),
    };
    let boolean = match boolean {
        Some(given) => given,
        None => kwargs.get::<Option<bool>>("boolean")?.unwrap_or(false),
    };
    kwargs.assert_all_used()?;
    if value.is_undefined() || (boolean && !value.is_true()) {
        Ok(default_value)
    } else {
        Ok(value)
    }
}

/// Jinja2's `indent` filter.
fn filter_indent(
    value: TemplateValue,
    width: Option<TemplateValue>,
    first: Option<bool>,
    blank: Option<bool>,
    kwargs: Kwargs,
) -> std::result::Result<TemplateValue, TemplateError> {
    let width = match width {
        Some(given) => Some(given),
        None => kwargs.get::<Option<TemplateValue>>("width")?,
    };
    let first = match first {
        Some(given) => given,
        None => kwargs.get::<Option<bool>>("first")?.unwrap_or(false),
    };
    let blank = match blank {
        Some(given) => given,
        None => kwargs.get::<Option<bool>>("blank")?.unwrap_or(false),
    };
    kwargs.assert_all_used()?;
    let indention = match &width {
        None => " ".repeat(4),
        Some(width) => match width.as_str() {
            Some(text) => text.to_string(),
            None => " ".repeat(usize::try_from(width.clone()).unwrap_or(0)),
        },
    };
    let Some(text) = value.as_str() else {
        return Err(invalid(format!("cannot indent a {}", value.kind())));
    };
    // The added line break makes a text ending in one keep its last, empty line apart from the others.
    let text = format!("{text}\n");
    let lines = splitlines(&text);
    let mut out = String::new();
    if blank {
        out.push_str(&lines.join(&format!("\n{indention}")));
    } else {
        for (index, line) in lines.iter().enumerate() {
            if index > 0 {
                out.push('\n');
                if !line.is_empty() {
                    out.push_str(&indention);
                }
            }
            out.push_str(line);
        }
    }
    if first {
        out.insert_str(0, &indention);
    }
    Ok(like(&value, out))
}

/// Jinja2's `tojson` filter with the default policies: JSON that is safe inside markup.
fn filter_tojson(
    value: TemplateValue,
    indent: Option<usize>,
    kwargs: Kwargs,
) -> std::result::Result<TemplateValue, TemplateError> {
    let indent = match indent {
        Some(given) => Some(given),
        None => kwargs.get::<Option<usize>>("indent")?,
    };
    kwargs.assert_all_used()?;
    let style = indent.map_or(JsonStyle::Default, JsonStyle::Indent);
    let text = json::dumps(&from_template(&value)?, style)
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
        .replace('\'', "\\u0027");
    Ok(TemplateValue::from_safe_string(text))
}

/// Methods of a Python string a template may call.
fn string_method(
    _state: &State,
    value: &TemplateValue,
    method: &str,
    args: &[TemplateValue],
) -> std::result::Result<TemplateValue, TemplateError> {
    let Some(text) = value.as_str() else {
        return Err(TemplateError::from(TemplateErrorKind::UnknownMethod));
    };
    let argument = |index: usize| args.get(index).and_then(|a| a.as_str());
    match (method, args.len()) {
        ("startswith", 1) => argument(0).map(|prefix| TemplateValue::from(text.starts_with(prefix))),
        ("endswith", 1) => argument(0).map(|suffix| TemplateValue::from(text.ends_with(suffix))),
        ("lower", 0) => Some(like(value, text.to_lowercase())),
        ("upper", 0) => Some(like(value, text.to_uppercase())),
        ("strip", 0) => Some(like(value, strip(text, None).to_string())),
        ("strip", 1) => argument(0).map(|chars| like(value, strip(text, Some(chars)).to_string())),
        ("replace", 2) => match (argument(0), argument(1)) {
            (Some(old), Some(new)) => Some(TemplateValue::from(text.replace(old, new))),
            _ => None,
        },
        _ => None,
    }
    .ok_or_else(|| TemplateError::from(TemplateErrorKind::UnknownMethod))
}

/// Environment shared by the renderers, so each template compiles once.
fn environment() -> &'static Environment<'static> {
    static ENVIRONMENT: OnceLock<Environment<'static>> = OnceLock::new();
    ENVIRONMENT.get_or_init(|| {
        let mut env = Environment::new();
        env.set_trim_blocks(true);
        env.set_lstrip_blocks(true);
        env.set_keep_trailing_newline(true);
        env.set_auto_escape_callback(auto_escape);
        env.set_formatter(format_value);
        env.set_unknown_method_callback(string_method);
        // Filters of Jinja2 the templates use, with the results Jinja2 gives.
        env.add_filter("default", filter_default);
        env.add_filter("d", filter_default);
        env.add_filter("indent", filter_indent);
        env.add_filter("tojson", filter_tojson);
        env.add_filter("lower", |value: TemplateValue| {
            like(&value, py_str(&value).to_lowercase())
        });
        env.add_filter("upper", |value: TemplateValue| {
            like(&value, py_str(&value).to_uppercase())
        });
        env.add_filter("trim", |value: TemplateValue, chars: Option<String>| {
            like(&value, strip(&py_str(&value), chars.as_deref()).to_string())
        });
        env.add_filter("string", |value: TemplateValue| like(&value, py_str(&value)));
        env.add_filter("safe", |value: TemplateValue| {
            TemplateValue::from_safe_string(py_str(&value))
        });
        let escaped = |value: TemplateValue| {
            if value.is_safe() {
                value
            } else {
                TemplateValue::from_safe_string(escape(&py_str(&value)))
            }
        };
        env.add_filter("escape", escaped);
        env.add_filter("e", escaped);
        env.add_test("none", |value: TemplateValue| is_none(&value));
        // Filters and functions of the builder.
        env.add_filter(
            "launch_param_attr",
            |value: TemplateValue, data_type: Option<TemplateValue>| -> std::result::Result<String, TemplateError> {
                let data_type = data_type.as_ref().and_then(|given| given.as_str());
                Ok(to_launch_param_attr(&from_template(&value)?, data_type))
            },
        );
        env.add_filter(
            "launch_arg_attr",
            |value: TemplateValue| -> std::result::Result<String, TemplateError> {
                Ok(to_launch_arg_attr(&from_template(&value)?))
            },
        );
        env.add_filter(
            "launch_param_value",
            |param: TemplateValue| -> std::result::Result<TemplateValue, TemplateError> {
                Ok(TemplateValue::from_safe_string(launch_param_value(&mapping(&param)?)?))
            },
        );
        env.add_filter(
            "yaml_param_value",
            |param: TemplateValue| -> std::result::Result<String, TemplateError> {
                yaml_param_value(&mapping(&param)?)
            },
        );
        env.add_filter(
            "set_parameter_attr",
            |param: TemplateValue| -> std::result::Result<String, TemplateError> {
                let param = mapping(&param)?;
                Ok(to_set_parameter_attr(value_of(&param)?, type_of(&param)))
            },
        );
        env.add_function(
            "launch_file_namespace",
            |node: TemplateValue| -> std::result::Result<TemplateValue, TemplateError> {
                let node = Value::Map(mapping(&node)?);
                Ok(to_template(launch_file_namespace(&node).unwrap_or(&Value::Null)))
            },
        );
        env.add_function(
            "launch_file_scoped",
            |node: TemplateValue| -> std::result::Result<bool, TemplateError> {
                Ok(launch_file_scoped(&Value::Map(mapping(&node)?)))
            },
        );
        for (name, source) in TEMPLATES {
            // A bundled template that does not compile is reported when it is rendered.
            let _ = env.add_template(name, source);
        }
        env
    })
}

/// The error of a failed rendering: what the engine says of it, without the place in the template.
fn render_error(error: &TemplateError) -> Box<Error> {
    let message = match error.detail() {
        Some("plain object is not iterable") => {
            return Error::unexpected_class("TypeError", "'NoneType' object is not iterable");
        }
        Some(detail) => detail.to_string(),
        None => error.kind().to_string(),
    };
    Error::unexpected(message)
}

/// Unified template rendering utility.
#[derive(Clone, Debug, Default)]
pub struct TemplateRenderer {
    /// Directories searched for a template instead of the bundled ones; empty for the bundled ones.
    pub template_dirs: Vec<String>,
}

impl TemplateRenderer {
    /// A renderer of the templates bundled with the package.
    pub fn new() -> TemplateRenderer {
        TemplateRenderer::default()
    }

    /// A renderer of the templates in the given directories, the first directory holding a name first.
    pub fn with_template_dirs<S: AsRef<str>>(template_dirs: &[S]) -> TemplateRenderer {
        TemplateRenderer {
            template_dirs: template_dirs.iter().map(|d| d.as_ref().to_string()).collect(),
        }
    }

    /// The text of a template rendered with the keys of `context` as its variables.
    pub fn render_template(&self, template_name: &str, context: &Value) -> Result<String> {
        let variables = match context {
            Value::Map(_) => to_template(context),
            other => {
                return Err(Error::unexpected(format!(
                    "the context of a template is a mapping, not {}",
                    other.py_type_name()
                )))
            }
        };
        let env = environment();
        if self.template_dirs.is_empty() {
            let template = env.get_template(template_name).map_err(|error| match error.kind() {
                TemplateErrorKind::TemplateNotFound => {
                    Error::unexpected_class("jinja2.exceptions.TemplateNotFound", template_name)
                }
                _ => render_error(&error),
            })?;
            return template.render(variables).map_err(|error| render_error(&error));
        }
        for directory in &self.template_dirs {
            let path = ospath::join2(directory, template_name);
            if !ospath::is_file(&path) {
                continue;
            }
            let source = files::read_text(&path)?;
            // Jinja2 reads any line ending as a line feed.
            let source = source.replace("\r\n", "\n").replace('\r', "\n");
            let template = env
                .template_from_named_str(template_name, &source)
                .map_err(|error| render_error(&error))?;
            return template.render(variables).map_err(|error| render_error(&error));
        }
        Err(Error::unexpected_class(
            "jinja2.exceptions.TemplateNotFound",
            template_name,
        ))
    }

    /// Render a template and write the text to `output_path`, replacing a file already there.
    pub fn render_template_to_file(&self, template_name: &str, output_path: &str, context: &Value) -> Result<()> {
        let content = self.render_template(template_name, context)?;
        files::make_parent_dirs(output_path)?;
        if ospath::exists(output_path) {
            std::fs::remove_file(output_path).map_err(|error| files::os_error(&error, output_path))?;
        }
        files::write_text(output_path, &content)
    }
}
