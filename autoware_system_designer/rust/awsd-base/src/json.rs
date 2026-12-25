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

//! JSON as Python's `json` module reads and writes it.

use crate::pyfmt;
use crate::value::{Map, Value};

/// Layout of `json.dumps`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JsonStyle {
    /// `json.dumps(value)`: one line, `", "` and `": "`.
    Default,
    /// `json.dumps(value, separators=(",", ":"))`.
    Compact,
    /// `json.dumps(value, indent=n)`.
    Indent(usize),
}

/// `json.loads(text)`; integers and floats stay apart and a mapping keeps the order of its keys.
pub fn loads(text: &str) -> Result<Value, String> {
    let parsed: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    Ok(from_serde(parsed))
}

fn from_serde(value: serde_json::Value) -> Value {
    match value {
        serde_json::Value::Null => Value::Null,
        serde_json::Value::Bool(b) => Value::Bool(b),
        serde_json::Value::Number(n) => match n.as_i64() {
            Some(i) => Value::Int(i),
            None => Value::Float(n.as_f64().unwrap_or(f64::NAN)),
        },
        serde_json::Value::String(s) => Value::Str(s),
        serde_json::Value::Array(items) => Value::List(items.into_iter().map(from_serde).collect()),
        serde_json::Value::Object(map) => Value::Map(
            map.into_iter()
                .map(|(k, v)| (Value::Str(k), from_serde(v)))
                .collect::<Map>(),
        ),
    }
}

/// `json.dumps(value, ensure_ascii=True)` in the given layout.
pub fn dumps(value: &Value, style: JsonStyle) -> String {
    let mut out = String::new();
    write_value(&mut out, value, style, 0);
    out
}

/// `json.dumps(value, sort_keys=True, ...)`.
pub fn dumps_sorted(value: &Value, style: JsonStyle) -> String {
    dumps(&sort_keys(value), style)
}

fn sort_keys(value: &Value) -> Value {
    match value {
        Value::List(items) => Value::List(items.iter().map(sort_keys).collect()),
        Value::Map(map) => {
            let mut pairs: Vec<(String, Value)> = map.iter().map(|(k, v)| (key_text(k), sort_keys(v))).collect();
            pairs.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Map(pairs.into_iter().collect())
        }
        other => other.clone(),
    }
}

/// Key of an object: `json` writes a key that is no string as the text of its JSON value.
fn key_text(key: &Value) -> String {
    match key {
        Value::Str(s) => s.clone(),
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => float_text(*f),
        other => other.py_str(),
    }
}

fn float_text(f: f64) -> String {
    if f.is_nan() {
        "NaN".to_string()
    } else if f.is_infinite() {
        if f > 0.0 { "Infinity" } else { "-Infinity" }.to_string()
    } else {
        pyfmt::float_repr(f)
    }
}

/// A string in double quotes with everything outside printable ASCII escaped, as `ensure_ascii` writes it.
pub fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    write_string(&mut out, s);
    out
}

fn write_string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (' '..='~').contains(&c) => out.push(c),
            c => {
                let mut units = [0u16; 2];
                for unit in c.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
        }
    }
    out.push('"');
}

fn newline(out: &mut String, indent: usize, level: usize) {
    out.push('\n');
    out.push_str(&" ".repeat(indent * level));
}

fn write_value(out: &mut String, value: &Value, style: JsonStyle, level: usize) {
    let item_separator = match style {
        JsonStyle::Default => ", ",
        JsonStyle::Compact | JsonStyle::Indent(_) => ",",
    };
    let key_separator = match style {
        JsonStyle::Compact => ":",
        JsonStyle::Default | JsonStyle::Indent(_) => ": ",
    };
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Int(i) => out.push_str(&i.to_string()),
        Value::Float(f) => out.push_str(&float_text(*f)),
        Value::Str(s) => write_string(out, s),
        Value::List(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(item_separator);
                }
                if let JsonStyle::Indent(indent) = style {
                    newline(out, indent, level + 1);
                }
                write_value(out, item, style, level + 1);
            }
            if let JsonStyle::Indent(indent) = style {
                newline(out, indent, level);
            }
            out.push(']');
        }
        Value::Map(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push('{');
            for (index, (key, item)) in map.iter().enumerate() {
                if index > 0 {
                    out.push_str(item_separator);
                }
                if let JsonStyle::Indent(indent) = style {
                    newline(out, indent, level + 1);
                }
                write_string(out, &key_text(key));
                out.push_str(key_separator);
                write_value(out, item, style, level + 1);
            }
            if let JsonStyle::Indent(indent) = style {
                newline(out, indent, level);
            }
            out.push('}');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{vlist, vmap};

    fn sample() -> Value {
        vmap! {"b" => vlist![1i64, 2.5f64, "é\n"], "a" => vmap!{}, "c" => Value::List(vec![]), "d" => Value::Null}
    }

    #[test]
    fn layouts_match_python() {
        assert_eq!(
            dumps(&sample(), JsonStyle::Default),
            r#"{"b": [1, 2.5, "\u00e9\n"], "a": {}, "c": [], "d": null}"#
        );
        assert_eq!(
            dumps(&sample(), JsonStyle::Compact),
            r#"{"b":[1,2.5,"\u00e9\n"],"a":{},"c":[],"d":null}"#
        );
        assert_eq!(
            dumps(&sample(), JsonStyle::Indent(2)),
            "{\n  \"b\": [\n    1,\n    2.5,\n    \"\\u00e9\\n\"\n  ],\n  \"a\": {},\n  \"c\": [],\n  \"d\": null\n}"
        );
    }

    #[test]
    fn sorted_keys_and_surrogates() {
        assert_eq!(
            dumps_sorted(&vmap! {"b" => 1i64, "a" => 2i64}, JsonStyle::Default),
            r#"{"a": 2, "b": 1}"#
        );
        assert_eq!(quote("😀"), "\"\\ud83d\\ude00\"");
    }

    #[test]
    fn loads_keeps_number_types_and_order() {
        let value = loads(r#"{"z": 1, "a": 1.0, "m": [true, null]}"#).unwrap();
        assert_eq!(value.py_repr(), "{'z': 1, 'a': 1.0, 'm': [True, None]}");
    }
}
