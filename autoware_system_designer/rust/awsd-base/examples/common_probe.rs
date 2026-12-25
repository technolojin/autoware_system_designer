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

//! Answers requests about the functions of `awsd_base::common`, for comparing them with the Python builder.
//!
//! A request is one line of JSON on stdin, `{"fn": name, "args": [...]}`, and its answer one line on stdout:
//! `{"ok": value}` or `{"err": [kind, message, ...]}`. A float is written `{"$f": "<repr>"}` and a mapping
//! `{"$m": [[key, value], ...]}`, so the type of a number and of a key is the one meant.

use std::io::{BufRead, Write};
use std::rc::Rc;

use awsd_base::common::parameter_types as pt;
use awsd_base::common::selectors::{self, Selector, SelectorValue, TopicRecord};
use awsd_base::common::{naming, quantity, substitutions};
use awsd_base::json::{self, JsonStyle};
use awsd_base::value::{Map, Value};
use awsd_base::{env, ospath, paths, pyfmt, vlist, vmap, yaml};

fn decode(value: &Value) -> Result<Value, String> {
    match value {
        Value::List(items) => items.iter().map(decode).collect::<Result<Vec<_>, _>>().map(Value::List),
        Value::Map(map) => {
            if let Some(text) = map.get_str("$f") {
                return text.parse::<f64>().map(Value::Float).map_err(|e| e.to_string());
            }
            let pairs = map
                .get("$m")
                .and_then(Value::as_list)
                .ok_or("a mapping is written {\"$m\": [...]}")?;
            let mut out = Map::new();
            for pair in pairs {
                match pair.items() {
                    [key, value] => out.insert(decode(key)?, decode(value)?),
                    _ => return Err("a pair has a key and a value".to_string()),
                };
            }
            Ok(Value::Map(out))
        }
        other => Ok(other.clone()),
    }
}

fn encode(value: &Value) -> Value {
    match value {
        Value::Float(number) => vmap! {"$f" => pyfmt::float_repr(*number)},
        Value::List(items) => Value::List(items.iter().map(encode).collect()),
        Value::Map(map) => {
            vmap! {"$m" => Value::List(map.iter().map(|(k, v)| vlist![encode(k), encode(v)]).collect())}
        }
        other => other.clone(),
    }
}

fn text(args: &[Value], index: usize) -> Result<&str, String> {
    args.get(index)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("argument {index} is no string"))
}

fn optional_text(args: &[Value], index: usize) -> Option<&str> {
    args.get(index).and_then(Value::as_str)
}

fn value(args: &[Value], index: usize) -> Result<&Value, String> {
    args.get(index).ok_or_else(|| format!("argument {index} is missing"))
}

fn texts(args: &[Value], index: usize) -> Result<Vec<&str>, String> {
    value(args, index)?
        .items()
        .iter()
        .map(|item| item.as_str().ok_or_else(|| "no string".to_string()))
        .collect()
}

fn float(args: &[Value], index: usize) -> Result<f64, String> {
    match value(args, index)? {
        Value::Float(number) => Ok(*number),
        _ => Err(format!("argument {index} is no float")),
    }
}

fn optional<T: Into<Value>>(item: Option<T>) -> Value {
    item.map_or(Value::Null, Into::into)
}

/// Matches of a pattern: the characters each one spans and its first group.
fn found(pattern: &regex::Regex, text: &str) -> Value {
    let column = |byte: usize| text[..byte].chars().count();
    Value::List(
        pattern
            .captures_iter(text)
            .filter_map(|captures| Some((captures.get(0)?, captures.get(1)?)))
            .map(|(whole, group)| vlist![column(whole.start()), column(whole.end()), group.as_str()])
            .collect(),
    )
}

fn selector_tree(selector: &Selector) -> Value {
    let value = match selector.value() {
        SelectorValue::None => Value::Null,
        SelectorValue::Text(text) => Value::from(text),
        SelectorValue::Fields(fields) => Value::List(fields.iter().map(|(k, v)| vlist![k, v]).collect()),
        SelectorValue::Names(names) => Value::List(names.iter().map(Value::from).collect()),
    };
    vlist![
        selector.kind().as_str(),
        value,
        Value::List(selector.children().iter().map(selector_tree).collect()),
        selector.path(),
        selector.describe()
    ]
}

fn strings(value: Option<&Value>) -> Vec<String> {
    value.map_or(&[][..], Value::items).iter().map(Value::py_str).collect()
}

fn record(value: &Value) -> Rc<TopicRecord> {
    let field = |name: &str| value.get_str(name).unwrap_or("").to_string();
    Rc::new(TopicRecord {
        topic: field("topic"),
        message_type: field("message_type"),
        node: field("node"),
        port: field("port"),
        entity: field("entity"),
        package: field("package"),
        domain: field("domain"),
        compute_unit: field("compute_unit"),
        subscribers: strings(value.get("subscribers")),
        within: strings(value.get("within")).into_iter().collect(),
        outputs_of: strings(value.get("outputs_of")).into_iter().collect(),
        inputs_of: strings(value.get("inputs_of")).into_iter().collect(),
        names: value
            .get("names")
            .map_or(&[][..], Value::items)
            .iter()
            .map(|pair| (pair.items()[0].py_str(), pair.items()[1].py_str()))
            .collect(),
    })
}

fn records(value: &Value) -> Vec<Rc<TopicRecord>> {
    value.items().iter().map(record).collect()
}

/// Places in the table of the records of a selection, which are the records of the table themselves.
fn places(table: &[Rc<TopicRecord>], selected: &[Rc<TopicRecord>]) -> Value {
    Value::List(
        selected
            .iter()
            .map(|record| optional(table.iter().position(|entry| Rc::ptr_eq(entry, record))))
            .collect(),
    )
}

fn answer(name: &str, args: &[Value]) -> Result<Value, Value> {
    let fault = |message: String| vlist!["probe", message];
    Ok(match name {
        "pascal_to_snake" => naming::pascal_to_snake(text(args, 0).map_err(fault)?).into(),
        "generate_unique_id" => {
            let namespace = texts(args, 0).map_err(fault)?;
            let components = texts(args, 2).map_err(fault)?;
            naming::generate_unique_id(&namespace, text(args, 1).map_err(fault)?, &components).into()
        }
        "generate_unique_id_of_text" => {
            let components = texts(args, 1).map_err(fault)?;
            naming::generate_unique_id_of_text(text(args, 0).map_err(fault)?, &components).into()
        }
        "parse_scaled" => match quantity::parse_scaled(value(args, 0).map_err(fault)?) {
            Ok(quantity) => optional(quantity),
            Err(error) => {
                let kind = match error {
                    quantity::QuantityError::Index => "IndexError",
                    quantity::QuantityError::Value(_) => "ValueError",
                    quantity::QuantityError::Overflow(_) => "OverflowError",
                    quantity::QuantityError::Range(_) => "Range",
                };
                return Err(vlist![kind, error.to_string()]);
            }
        },
        "var_pattern" => found(substitutions::var_pattern(), text(args, 0).map_err(fault)?),
        "observed_pattern" => found(selectors::observed_pattern(), text(args, 0).map_err(fault)?),
        "observed_mode" => optional(selectors::observed_mode(&texts(args, 0).map_err(fault)?)),
        "normalize_type_name" => optional(pt::normalize_type_name(value(args, 0).map_err(fault)?)),
        "canonical_type_name" => optional(pt::canonical_type_name(value(args, 0).map_err(fault)?)),
        "is_supported_parameter_type" => pt::is_supported_parameter_type(optional_text(args, 0)).into(),
        "is_numeric_type" => pt::is_numeric_type(optional_text(args, 0)).into(),
        "is_integer_type" => pt::is_integer_type(optional_text(args, 0)).into(),
        "coerce_numeric_value" => {
            match pt::coerce_numeric_value(value(args, 0).map_err(fault)?, optional_text(args, 1)) {
                Ok(coerced) => coerced,
                Err(error) => {
                    let kind = match error.kind {
                        pt::NumericErrorKind::Value => "ValueError",
                        pt::NumericErrorKind::Overflow => "OverflowError",
                        pt::NumericErrorKind::InvalidOperation => "InvalidOperation",
                        pt::NumericErrorKind::Range => "Range",
                    };
                    return Err(vlist![kind, error.to_string()]);
                }
            }
        }
        "float_text" => pt::float_text(float(args, 0).map_err(fault)?).into(),
        "scalar_text" => pt::scalar_text(value(args, 0).map_err(fault)?).into(),
        "exponent_float" => pt::exponent_float().is_match(text(args, 0).map_err(fault)?).into(),
        "has_substitution" => pt::has_substitution(text(args, 0).map_err(fault)?).into(),
        "blank_substitutions" => pt::blank_substitutions(text(args, 0).map_err(fault)?).into(),
        "read_untyped_text" => {
            let (read, data_type) = pt::read_untyped_text(text(args, 0).map_err(fault)?);
            vlist![read, optional(data_type)]
        }
        "typed_parameter_value" => pt::typed_parameter_value(value(args, 0).map_err(fault)?, optional_text(args, 1)),
        "is_launch_text" => pt::is_launch_text(value(args, 0).map_err(fault)?, optional_text(args, 1)).into(),
        "to_launch_param_attr" => {
            pt::to_launch_param_attr(value(args, 0).map_err(fault)?, optional_text(args, 1)).into()
        }
        "to_set_parameter_attr" => {
            pt::to_set_parameter_attr(value(args, 0).map_err(fault)?, optional_text(args, 1)).into()
        }
        "escape_launch_substitutions" => pt::escape_launch_substitutions(text(args, 0).map_err(fault)?).into(),
        "to_launch_arg_attr" => pt::to_launch_arg_attr(value(args, 0).map_err(fault)?).into(),
        "parse_selector" => match selectors::parse_selector(value(args, 0).map_err(fault)?, "") {
            Ok(selector) => {
                let atoms = selectors::atoms(&selector, false);
                let atoms = atoms
                    .iter()
                    .map(|(atom, negated)| vlist![atom.path(), *negated])
                    .collect();
                vlist![selector_tree(&selector), Value::List(atoms)]
            }
            Err(error) => return Err(vlist!["SelectorError", error.to_string(), error.message, error.path]),
        },
        "compile_glob" => selectors::compile_glob(text(args, 0).map_err(fault)?, text(args, 1).map_err(fault)?)
            .pattern()
            .into(),
        "glob_match" => selectors::glob_match(
            text(args, 0).map_err(fault)?,
            text(args, 1).map_err(fault)?,
            text(args, 2).map_err(fault)?,
        )
        .into(),
        "name_in" => optional(record(value(args, 0).map_err(fault)?).name_in(optional_text(args, 1))),
        "evaluate" => {
            let selector = selectors::parse_selector(value(args, 0).map_err(fault)?, "")
                .map_err(|error| vlist!["SelectorError", error.to_string(), error.message, error.path])?;
            let table = records(value(args, 1).map_err(fault)?);
            let domain = optional_text(args, 2);
            let selection = selectors::evaluate(&selector, &table, domain);
            let matched: Vec<Value> = table
                .iter()
                .map(|record| selectors::matches(&selector, record, domain).into())
                .collect();
            let unmatched = selection
                .unmatched
                .iter()
                .map(|atom| vlist![atom.path(), atom.describe()])
                .collect();
            vlist![
                places(&table, &selection.records),
                Value::List(unmatched),
                Value::List(matched)
            ]
        }
        "topics_by_name" => {
            let table = records(value(args, 0).map_err(fault)?);
            let grouped = selectors::topics_by_name(&table, optional_text(args, 1));
            Value::List(
                grouped
                    .iter()
                    .map(|(name, group)| vlist![name, places(&table, group)])
                    .collect(),
            )
        }
        "space_characters" => Value::List(
            (0..=0x10ffffu32)
                .filter_map(char::from_u32)
                .filter(|c| pyfmt::is_space(*c))
                .map(|c| Value::from(c as usize))
                .collect(),
        ),
        "decimal_digits" => Value::List(
            (0..=0x10ffffu32)
                .filter_map(char::from_u32)
                .filter_map(|c| pyfmt::decimal_digit(c).map(|digit| vlist![c as usize, digit as usize]))
                .collect(),
        ),
        // What the YAML module gives, to tell a difference of its own from one of the functions built on it.
        "yaml_load" => match yaml::load(text(args, 0).map_err(fault)?, yaml::Flavor::Safe) {
            Ok(loaded) => loaded,
            Err(error) => return Err(vlist!["YamlError", error.message]),
        },
        "yaml_flow" => {
            let options = yaml::DumpOptions {
                default_flow_style: true,
                width: 1_000_000_000,
                ..yaml::DumpOptions::default()
            };
            yaml::dump(value(args, 0).map_err(fault)?, &options).into()
        }
        // The modules of paths and of the environment, which the tests of this crate cover as well.
        "ospath_join" => ospath::join(text(args, 0).map_err(fault)?, &texts(args, 1).map_err(fault)?).into(),
        "ospath_normpath" => ospath::normpath(text(args, 0).map_err(fault)?).into(),
        "ospath_abspath" => ospath::abspath(text(args, 0).map_err(fault)?).into(),
        "ospath_realpath" => ospath::realpath(text(args, 0).map_err(fault)?).into(),
        "ospath_relpath" => ospath::relpath(text(args, 0).map_err(fault)?, text(args, 1).map_err(fault)?).into(),
        "ospath_basename" => ospath::basename(text(args, 0).map_err(fault)?).into(),
        "ospath_dirname" => ospath::dirname(text(args, 0).map_err(fault)?).into(),
        "ospath_splitext" => {
            let (root, extension) = ospath::splitext(text(args, 0).map_err(fault)?);
            vlist![root, extension]
        }
        "ospath_pathlib_str" => ospath::pathlib_str(text(args, 0).map_err(fault)?).into(),
        "validate_path_segment" => match paths::validate_path_segment_value(value(args, 0).map_err(fault)?, "name") {
            Ok(segment) => segment.into(),
            Err(error) => return Err(vlist!["ValidationError", error.message.clone()]),
        },
        "contract_workspace_paths" => {
            paths::contract_workspace_paths(value(args, 0).map_err(fault)?, optional_text(args, 1))
        }
        "expand_workspace_paths" => {
            paths::expand_workspace_paths(value(args, 0).map_err(fault)?, optional_text(args, 1))
        }
        "has_workspace_token" => paths::has_workspace_token(value(args, 0).map_err(fault)?).into(),
        "derive_workspace_root" => optional(paths::derive_workspace_root(
            text(args, 0).map_err(fault)?,
            text(args, 1).map_err(fault)?,
        )),
        "is_within" => paths::is_within(text(args, 0).map_err(fault)?, text(args, 1).map_err(fault)?).into(),
        "owning_package" => match paths::owning_package(text(args, 0).map_err(fault)?) {
            Some((name, directory)) => vlist![optional(name), directory],
            None => vlist![Value::Null, Value::Null],
        },
        "truthy" => env::truthy(text(args, 0).map_err(fault)?).into(),
        "float_repr" => pyfmt::float_repr(float(args, 0).map_err(fault)?).into(),
        "strip" => pyfmt::strip(text(args, 0).map_err(fault)?).into(),
        "parse_float" => optional(pyfmt::parse_float(text(args, 0).map_err(fault)?)),
        other => return Err(fault(format!("unknown function {other}"))),
    })
}

fn main() {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = std::io::BufWriter::new(stdout.lock());
    for line in stdin.lock().lines() {
        let line = line.expect("request");
        let request = json::loads(&line).and_then(|request| {
            let name = request.get_str("fn").unwrap_or("").to_string();
            decode(request.get("args").unwrap_or(&Value::Null)).map(|args| (name, args))
        });
        let reply = match request {
            Ok((name, args)) => match answer(&name, args.items()) {
                Ok(result) => vmap! {"ok" => encode(&result)},
                Err(error) => vmap! {"err" => encode(&error)},
            },
            Err(message) => vmap! {"err" => vlist!["probe", message]},
        };
        writeln!(out, "{}", json::dumps(&reply, JsonStyle::Default)).expect("write");
    }
}
