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

/// `json.loads(text)` as Python's decoder reads: `NaN`, `Infinity` and `-Infinity` are floats, and a document
/// that cannot be read fails with the text of Python's `JSONDecodeError`. An integer outside 64 bits is read as a
/// float.
pub fn loads_python(text: &str) -> Result<Value, String> {
    let mut decoder = Decoder {
        text,
        bytes: text.as_bytes(),
        depth: 0,
    };
    if text.starts_with('\u{feff}') {
        return Err(decoder.error("Unexpected UTF-8 BOM (decode using utf-8-sig)", 0));
    }
    let start = decoder.skip_whitespace(0);
    let (value, end) = decoder.value(start)?;
    let end = decoder.skip_whitespace(end);
    if end != text.len() {
        return Err(decoder.error("Extra data", end));
    }
    Ok(value)
}

/// Nesting at which Python gives up with a `RecursionError`.
const MAX_DEPTH: usize = 990;

/// A value read from a text and the place after it, or the message of the decoding error.
type Decoded = Result<(Value, usize), String>;

struct Decoder<'a> {
    text: &'a str,
    bytes: &'a [u8],
    depth: usize,
}

impl Decoder<'_> {
    /// `JSONDecodeError(message, doc, pos)` as text; positions count characters.
    fn error(&self, message: &str, at: usize) -> String {
        let before = &self.text[..at.min(self.text.len())];
        let position = before.chars().count();
        let line = before.matches('\n').count() + 1;
        let column = match before.rfind('\n') {
            Some(index) => before[index + 1..].chars().count() + 1,
            None => position + 1,
        };
        format!("{message}: line {line} column {column} (char {position})")
    }

    fn skip_whitespace(&self, mut at: usize) -> usize {
        while matches!(self.bytes.get(at), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            at += 1;
        }
        at
    }

    fn value(&mut self, at: usize) -> Decoded {
        let rest = &self.bytes[at.min(self.bytes.len())..];
        match rest.first() {
            Some(b'"') => self.string(at + 1).map(|(text, end)| (Value::Str(text), end)),
            Some(b'{') => self.nested(at, Self::object),
            Some(b'[') => self.nested(at, Self::array),
            Some(b'n') if rest.starts_with(b"null") => Ok((Value::Null, at + 4)),
            Some(b't') if rest.starts_with(b"true") => Ok((Value::Bool(true), at + 4)),
            Some(b'f') if rest.starts_with(b"false") => Ok((Value::Bool(false), at + 5)),
            Some(b'N') if rest.starts_with(b"NaN") => Ok((Value::Float(f64::NAN), at + 3)),
            Some(b'I') if rest.starts_with(b"Infinity") => Ok((Value::Float(f64::INFINITY), at + 8)),
            _ => match self.number(at) {
                Some(found) => Ok(found),
                None if rest.starts_with(b"-Infinity") => Ok((Value::Float(f64::NEG_INFINITY), at + 9)),
                None => Err(self.error("Expecting value", at)),
            },
        }
    }

    fn nested(&mut self, at: usize, read: fn(&mut Self, usize) -> Decoded) -> Decoded {
        if self.depth >= MAX_DEPTH {
            return Err("maximum recursion depth exceeded while decoding a JSON document".to_string());
        }
        self.depth += 1;
        let found = read(self, at + 1);
        self.depth -= 1;
        found
    }

    /// `-?(0|[1-9][0-9]*)(\.[0-9]+)?([eE][-+]?[0-9]+)?` at a position.
    fn number(&self, at: usize) -> Option<(Value, usize)> {
        let digits = |mut index: usize| {
            while matches!(self.bytes.get(index), Some(b'0'..=b'9')) {
                index += 1;
            }
            index
        };
        let mut end = at;
        if self.bytes.get(end) == Some(&b'-') {
            end += 1;
        }
        end = match self.bytes.get(end) {
            Some(b'0') => end + 1,
            Some(b'1'..=b'9') => digits(end),
            _ => return None,
        };
        let mut is_float = false;
        if self.bytes.get(end) == Some(&b'.') && matches!(self.bytes.get(end + 1), Some(b'0'..=b'9')) {
            end = digits(end + 1);
            is_float = true;
        }
        if matches!(self.bytes.get(end), Some(b'e' | b'E')) {
            let mut exponent = end + 1;
            if matches!(self.bytes.get(exponent), Some(b'-' | b'+')) {
                exponent += 1;
            }
            if matches!(self.bytes.get(exponent), Some(b'0'..=b'9')) {
                end = digits(exponent);
                is_float = true;
            }
        }
        let text = &self.text[at..end];
        if !is_float {
            if let Ok(number) = text.parse::<i64>() {
                return Some((Value::Int(number), end));
            }
        }
        text.parse::<f64>().ok().map(|number| (Value::Float(number), end))
    }

    /// The string whose opening quote ends before `begin`.
    fn string(&self, begin: usize) -> Result<(String, usize), String> {
        let unterminated = || self.error("Unterminated string starting at", begin - 1);
        let mut out = String::new();
        let mut at = begin;
        loop {
            let chunk_start = at;
            while let Some(byte) = self.bytes.get(at) {
                if matches!(byte, b'"' | b'\\') || *byte < 0x20 {
                    break;
                }
                at += 1;
            }
            out.push_str(&self.text[chunk_start..at]);
            match self.bytes.get(at) {
                None => return Err(unterminated()),
                Some(b'"') => return Ok((out, at + 1)),
                Some(b'\\') => {}
                Some(_) => return Err(self.error("Invalid control character at", at)),
            }
            let escape = *self.bytes.get(at + 1).ok_or_else(unterminated)?;
            at += 2;
            let character = match escape {
                b'"' => '"',
                b'\\' => '\\',
                b'/' => '/',
                b'b' => '\u{8}',
                b'f' => '\u{c}',
                b'n' => '\n',
                b'r' => '\r',
                b't' => '\t',
                b'u' => {
                    let unit = self
                        .hex4(at)
                        .ok_or_else(|| self.error("Invalid \\uXXXX escape", at - 1))?;
                    at += 4;
                    let mut code = u32::from(unit);
                    if (0xd800..0xdc00).contains(&code) && self.bytes[at..].starts_with(b"\\u") {
                        if let Some(low) = self.hex4(at + 2).filter(|low| (0xdc00..0xe000).contains(low)) {
                            code = 0x10000 + ((code - 0xd800) << 10) + (u32::from(low) - 0xdc00);
                            at += 6;
                        }
                    }
                    // A surrogate that stands alone is no character of a Rust string.
                    char::from_u32(code).unwrap_or('\u{fffd}')
                }
                _ => return Err(self.error("Invalid \\escape", at - 2)),
            };
            out.push(character);
        }
    }

    fn hex4(&self, at: usize) -> Option<u16> {
        let digits = self.bytes.get(at..at + 4)?;
        if !digits.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        u16::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()
    }

    /// The object whose opening brace ends before `at`.
    fn object(&mut self, at: usize) -> Decoded {
        let mut map = Map::new();
        let mut at = self.skip_whitespace(at);
        if self.bytes.get(at) == Some(&b'}') {
            return Ok((Value::Map(map), at + 1));
        }
        loop {
            if self.bytes.get(at) != Some(&b'"') {
                return Err(self.error("Expecting property name enclosed in double quotes", at));
            }
            let (key, end) = self.string(at + 1)?;
            at = self.skip_whitespace(end);
            if self.bytes.get(at) != Some(&b':') {
                return Err(self.error("Expecting ':' delimiter", at));
            }
            at = self.skip_whitespace(at + 1);
            let (value, end) = self.value(at)?;
            map.insert(key, value);
            at = self.skip_whitespace(end);
            match self.bytes.get(at) {
                Some(b'}') => return Ok((Value::Map(map), at + 1)),
                Some(b',') => at = self.skip_whitespace(at + 1),
                _ => return Err(self.error("Expecting ',' delimiter", at)),
            }
        }
    }

    /// The array whose opening bracket ends before `at`.
    fn array(&mut self, at: usize) -> Decoded {
        let mut items = Vec::new();
        let mut at = self.skip_whitespace(at);
        if self.bytes.get(at) == Some(&b']') {
            return Ok((Value::List(items), at + 1));
        }
        loop {
            let (value, end) = self.value(at)?;
            items.push(value);
            at = self.skip_whitespace(end);
            match self.bytes.get(at) {
                Some(b']') => return Ok((Value::List(items), at + 1)),
                Some(b',') => at = self.skip_whitespace(at + 1),
                _ => return Err(self.error("Expecting ',' delimiter", at)),
            }
        }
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
    fn loads_python_reads_what_python_writes() {
        let value =
            loads_python(" {\"z\": -0, \"a\": [1.0, -2e3, NaN, Infinity, -Infinity], \"s\": \"\\ud83d\\ude00\\n\"} ");
        assert_eq!(
            value.unwrap().py_repr(),
            "{'z': 0, 'a': [1.0, -2000.0, nan, inf, -inf], 's': '😀\\n'}"
        );
        assert_eq!(
            loads_python("").unwrap_err(),
            "Expecting value: line 1 column 1 (char 0)"
        );
        assert_eq!(
            loads_python("[1,]").unwrap_err(),
            "Expecting value: line 1 column 4 (char 3)"
        );
        assert_eq!(
            loads_python("{\"a\":1,\n}").unwrap_err(),
            "Expecting property name enclosed in double quotes: line 2 column 1 (char 8)"
        );
        assert_eq!(
            loads_python("{\"a\" 1}").unwrap_err(),
            "Expecting ':' delimiter: line 1 column 6 (char 5)"
        );
        assert_eq!(
            loads_python("[1 2]").unwrap_err(),
            "Expecting ',' delimiter: line 1 column 4 (char 3)"
        );
        assert_eq!(loads_python("1 2").unwrap_err(), "Extra data: line 1 column 3 (char 2)");
        assert_eq!(
            loads_python("\"é").unwrap_err(),
            "Unterminated string starting at: line 1 column 1 (char 0)"
        );
        assert_eq!(
            loads_python("\"\\x\"").unwrap_err(),
            "Invalid \\escape: line 1 column 2 (char 1)"
        );
        assert_eq!(
            loads_python("\"\\u12\"").unwrap_err(),
            "Invalid \\uXXXX escape: line 1 column 3 (char 2)"
        );
        assert_eq!(
            loads_python("\"a\nb\"").unwrap_err(),
            "Invalid control character at: line 1 column 3 (char 2)"
        );
        assert_eq!(loads_python("01").unwrap_err(), "Extra data: line 1 column 2 (char 1)");
        assert_eq!(
            loads_python("-").unwrap_err(),
            "Expecting value: line 1 column 1 (char 0)"
        );
    }

    #[test]
    fn loads_keeps_number_types_and_order() {
        let value = loads(r#"{"z": 1, "a": 1.0, "m": [true, null]}"#).unwrap();
        assert_eq!(value.py_repr(), "{'z': 1, 'a': 1.0, 'm': [True, None]}");
    }
}
