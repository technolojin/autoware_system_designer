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

//! JSON as `json.loads` of Python 3.12 reads it: what it accepts beyond the standard (`NaN`, `Infinity`, an
//! integer of any size, a key given twice) and the text of its errors.
//!
//! What differs: a string cannot hold half of a surrogate pair, so `\ud800` alone reads as U+FFFD.

use awsd_base::Value;
use indexmap::IndexMap;

use crate::python::PyError;

/// A value of a JSON text with the types Python gives it.
#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Int(i64),
    /// An integer outside 64 bits, as its digits.
    BigInt(String),
    Float(f64),
    Str(String),
    List(Vec<Json>),
    Dict(IndexMap<String, Json>),
}

impl Json {
    /// `type(value).__name__`.
    pub fn type_name(&self) -> &'static str {
        match self {
            Json::Null => "NoneType",
            Json::Bool(_) => "bool",
            Json::Int(_) | Json::BigInt(_) => "int",
            Json::Float(_) => "float",
            Json::Str(_) => "str",
            Json::List(_) => "list",
            Json::Dict(_) => "dict",
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(text) => Some(text),
            _ => None,
        }
    }

    /// The value for a YAML or JSON writer; the digits of an integer outside 64 bits where there is one.
    pub fn to_value(&self) -> Result<Value, &str> {
        Ok(match self {
            Json::Null => Value::Null,
            Json::Bool(flag) => Value::Bool(*flag),
            Json::Int(number) => Value::Int(*number),
            Json::BigInt(digits) => return Err(digits),
            Json::Float(number) => Value::Float(*number),
            Json::Str(text) => Value::Str(text.clone()),
            Json::List(items) => Value::List(items.iter().map(Json::to_value).collect::<Result<_, _>>()?),
            Json::Dict(map) => {
                let mut out = awsd_base::Map::new();
                for (key, value) in map {
                    out.insert(key.as_str(), value.to_value()?);
                }
                Value::Map(out)
            }
        })
    }
}

/// Nesting at which the decoder of CPython 3.12 gives up: an array or an object this deep is not entered.
const RECURSION_LIMIT: usize = 9998;

struct Decoder<'a> {
    text: &'a [char],
    depth: usize,
}

fn is_whitespace(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r')
}

impl Decoder<'_> {
    /// `JSONDecodeError(message, doc, position)`: the message with the line, the column and the character.
    fn error(&self, message: &str, position: usize) -> PyError {
        let before = &self.text[..position.min(self.text.len())];
        let line = before.iter().filter(|c| **c == '\n').count() + 1;
        let column = match before.iter().rposition(|c| *c == '\n') {
            Some(newline) => position - newline,
            None => position + 1,
        };
        PyError::new(
            "json.decoder.JSONDecodeError",
            format!("{message}: line {line} column {column} (char {position})"),
        )
    }

    fn at(&self, index: usize) -> Option<char> {
        self.text.get(index).copied()
    }

    fn skip_whitespace(&self, mut index: usize) -> usize {
        while self.at(index).is_some_and(is_whitespace) {
            index += 1;
        }
        index
    }

    fn starts_with(&self, index: usize, word: &str) -> bool {
        word.chars()
            .enumerate()
            .all(|(offset, c)| self.at(index + offset) == Some(c))
    }

    /// Enter an array or an object, unless it is nested too deep.
    fn enter(&mut self, what: &str) -> Result<(), PyError> {
        self.depth += 1;
        if self.depth >= RECURSION_LIMIT {
            return Err(PyError::recursion_error(format!(
                "maximum recursion depth exceeded while decoding a JSON {what} from a unicode string"
            )));
        }
        Ok(())
    }

    /// The value at `index` and the index after it.
    fn scan_once(&mut self, index: usize) -> Result<(Json, usize), PyError> {
        let Some(first) = self.at(index) else {
            return Err(self.error("Expecting value", index));
        };
        match first {
            '"' => {
                let (text, end) = self.scan_string(index + 1)?;
                return Ok((Json::Str(text), end));
            }
            '{' => {
                self.enter("object")?;
                let result = self.parse_object(index + 1);
                self.depth -= 1;
                return result;
            }
            '[' => {
                self.enter("array")?;
                let result = self.parse_array(index + 1);
                self.depth -= 1;
                return result;
            }
            'n' if self.starts_with(index, "null") => return Ok((Json::Null, index + 4)),
            't' if self.starts_with(index, "true") => return Ok((Json::Bool(true), index + 4)),
            'f' if self.starts_with(index, "false") => return Ok((Json::Bool(false), index + 5)),
            'N' if self.starts_with(index, "NaN") => return Ok((Json::Float(f64::NAN), index + 3)),
            'I' if self.starts_with(index, "Infinity") => return Ok((Json::Float(f64::INFINITY), index + 8)),
            '-' if self.starts_with(index, "-Infinity") => return Ok((Json::Float(f64::NEG_INFINITY), index + 9)),
            _ => {}
        }
        self.match_number(index)
    }

    /// A number: an integer without a fraction and an exponent, else a float.
    fn match_number(&self, start: usize) -> Result<(Json, usize), PyError> {
        let digit = |index: usize| self.at(index).is_some_and(|c| c.is_ascii_digit());
        let mut index = start;
        if self.at(index) == Some('-') {
            index += 1;
        }
        match self.at(index) {
            Some('1'..='9') => {
                while digit(index) {
                    index += 1;
                }
            }
            Some('0') => index += 1,
            _ => return Err(self.error("Expecting value", start)),
        }
        let mut is_float = false;
        if self.at(index) == Some('.') && digit(index + 1) {
            is_float = true;
            index += 2;
            while digit(index) {
                index += 1;
            }
        }
        if matches!(self.at(index), Some('e' | 'E')) {
            let mut exponent = index + 1;
            if matches!(self.at(exponent), Some('-' | '+')) {
                exponent += 1;
            }
            if digit(exponent) {
                while digit(exponent) {
                    exponent += 1;
                }
                is_float = true;
                index = exponent;
            }
        }
        let text: String = self.text[start..index].iter().collect();
        let value = if is_float {
            Json::Float(text.parse::<f64>().unwrap_or(f64::NAN))
        } else {
            match text.parse::<i64>() {
                Ok(number) => Json::Int(number),
                Err(_) => Json::BigInt(text),
            }
        };
        Ok((value, index))
    }

    /// Four hexadecimal digits from `index`; None when one of them is another character.
    fn hex4(&self, index: usize) -> Option<u32> {
        let mut code = 0;
        for offset in 0..4 {
            code = code * 16 + self.at(index + offset)?.to_digit(16)?;
        }
        Some(code)
    }

    /// The string whose opening quote precedes `end`, and the index after its closing quote.
    fn scan_string(&self, mut end: usize) -> Result<(String, usize), PyError> {
        let begin = end - 1;
        let length = self.text.len();
        let mut out = String::new();
        loop {
            // Up to the end of the string or the next escape.
            let mut next = end;
            let mut stop = None;
            while let Some(c) = self.at(next) {
                if c == '"' || c == '\\' {
                    stop = Some(c);
                    break;
                }
                if c <= '\u{1f}' {
                    return Err(self.error("Invalid control character at", next));
                }
                next += 1;
            }
            let Some(stop) = stop else {
                return Err(self.error("Unterminated string starting at", begin));
            };
            out.extend(self.text[end..next].iter());
            next += 1;
            if stop == '"' {
                return Ok((out, next));
            }
            let Some(escape) = self.at(next) else {
                return Err(self.error("Unterminated string starting at", begin));
            };
            if escape != 'u' {
                end = next + 1;
                out.push(match escape {
                    '"' | '\\' | '/' => escape,
                    'b' => '\u{8}',
                    'f' => '\u{c}',
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    _ => return Err(self.error("Invalid \\escape", end - 2)),
                });
                continue;
            }
            next += 1;
            end = next + 4;
            if end >= length {
                return Err(self.error("Invalid \\uXXXX escape", next - 1));
            }
            let Some(mut code) = self.hex4(next) else {
                return Err(self.error("Invalid \\uXXXX escape", end - 5));
            };
            // Two escapes that are the halves of a surrogate pair make one character.
            if (0xD800..=0xDBFF).contains(&code)
                && end + 6 < length
                && self.at(end) == Some('\\')
                && self.at(end + 1) == Some('u')
            {
                let Some(low) = self.hex4(end + 2) else {
                    return Err(self.error("Invalid \\uXXXX escape", end + 1));
                };
                if (0xDC00..=0xDFFF).contains(&low) {
                    code = 0x10000 + (((code - 0xD800) << 10) | (low - 0xDC00));
                    end += 6;
                }
            }
            out.push(char::from_u32(code).unwrap_or('\u{fffd}'));
        }
    }

    /// The object whose opening brace precedes `index`. A key given again keeps its place and takes the later
    /// value.
    fn parse_object(&mut self, mut index: usize) -> Result<(Json, usize), PyError> {
        let mut pairs: IndexMap<String, Json> = IndexMap::new();
        index = self.skip_whitespace(index);
        if self.at(index) != Some('}') {
            loop {
                if self.at(index) != Some('"') {
                    return Err(self.error("Expecting property name enclosed in double quotes", index));
                }
                let (key, next) = self.scan_string(index + 1)?;
                index = self.skip_whitespace(next);
                if self.at(index) != Some(':') {
                    return Err(self.error("Expecting ':' delimiter", index));
                }
                index = self.skip_whitespace(index + 1);
                let (value, next) = self.scan_once(index)?;
                pairs.insert(key, value);
                index = self.skip_whitespace(next);
                match self.at(index) {
                    Some('}') => break,
                    Some(',') => {}
                    _ => return Err(self.error("Expecting ',' delimiter", index)),
                }
                index = self.skip_whitespace(index + 1);
            }
        }
        Ok((Json::Dict(pairs), index + 1))
    }

    /// The array whose opening bracket precedes `index`.
    fn parse_array(&mut self, mut index: usize) -> Result<(Json, usize), PyError> {
        let mut values = Vec::new();
        index = self.skip_whitespace(index);
        if self.at(index) != Some(']') {
            loop {
                let (value, next) = self.scan_once(index)?;
                values.push(value);
                index = self.skip_whitespace(next);
                match self.at(index) {
                    Some(']') => break,
                    Some(',') => {}
                    _ => return Err(self.error("Expecting ',' delimiter", index)),
                }
                index = self.skip_whitespace(index + 1);
            }
        }
        Ok((Json::List(values), index + 1))
    }
}

/// `json.loads(text)`: the value, or the exception Python raises.
///
/// An array or an object nested thousands deep is read on the stack: run on a thread with room for it.
pub fn loads(text: &str) -> Result<Json, PyError> {
    let chars: Vec<char> = text.chars().collect();
    let mut decoder = Decoder { text: &chars, depth: 0 };
    if chars.first() == Some(&'\u{feff}') {
        return Err(decoder.error("Unexpected UTF-8 BOM (decode using utf-8-sig)", 0));
    }
    let start = decoder.skip_whitespace(0);
    let (value, end) = decoder.scan_once(start)?;
    let end = decoder.skip_whitespace(end);
    if end != chars.len() {
        return Err(decoder.error("Extra data", end));
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error(text: &str) -> String {
        loads(text).unwrap_err().message
    }

    #[test]
    fn values_as_python_reads_them() {
        let value = loads(
            r#" {"a": [1, -0, 2.0, 1e5, 1E+5, -0.0, null, true, false], "b": "x\n\u00e9\ud83d\ude00\/", "a": 3} "#,
        );
        let Json::Dict(map) = value.unwrap() else {
            panic!("no object")
        };
        // The key given twice keeps its place and takes the later value.
        assert_eq!(map.keys().collect::<Vec<_>>(), ["a", "b"]);
        assert_eq!(map["a"], Json::Int(3));
        assert_eq!(map["b"], Json::Str("x\n\u{e9}\u{1f600}/".to_string()));
        let Json::List(items) = loads("[1, -0, 2.0, 1e5, 1E+5, 0e0, null, true, false, 1e400, -1e400]").unwrap() else {
            panic!("no array")
        };
        assert_eq!(
            items[..9],
            [
                Json::Int(1),
                Json::Int(0),
                Json::Float(2.0),
                Json::Float(100000.0),
                Json::Float(100000.0),
                Json::Float(0.0),
                Json::Null,
                Json::Bool(true),
                Json::Bool(false),
            ]
        );
        assert_eq!(items[9..], [Json::Float(f64::INFINITY), Json::Float(f64::NEG_INFINITY)]);
        assert!(matches!(loads("NaN").unwrap(), Json::Float(number) if number.is_nan()));
        assert_eq!(loads("-Infinity").unwrap(), Json::Float(f64::NEG_INFINITY));
        assert_eq!(
            loads("-0123456789012345678901234567890").unwrap_err().message,
            "Extra data: line 1 column 3 (char 2)"
        );
        assert_eq!(
            loads("123456789012345678901234567890").unwrap(),
            Json::BigInt("123456789012345678901234567890".to_string())
        );
        assert_eq!(loads("-9223372036854775808").unwrap(), Json::Int(i64::MIN));
        assert_eq!(
            loads("9223372036854775808").unwrap(),
            Json::BigInt("9223372036854775808".to_string())
        );
        assert_eq!(loads("\"\\ud83dx\"").unwrap(), Json::Str("\u{fffd}x".to_string()));
        assert_eq!(loads(" \n 1 \n").unwrap(), Json::Int(1));
        assert_eq!(loads("\"\u{7f}\"").unwrap(), Json::Str("\u{7f}".to_string()));
    }

    /// The messages of `json.loads` of Python 3.12.
    #[test]
    fn errors_have_the_text_of_python() {
        for (text, message) in [
            ("", "Expecting value: line 1 column 1 (char 0)"),
            (
                "{",
                "Expecting property name enclosed in double quotes: line 1 column 2 (char 1)",
            ),
            ("{\"a\"", "Expecting ':' delimiter: line 1 column 5 (char 4)"),
            ("{\"a\":", "Expecting value: line 1 column 6 (char 5)"),
            (
                "{\"a\":1,}",
                "Expecting property name enclosed in double quotes: line 1 column 8 (char 7)",
            ),
            ("[1,]", "Expecting value: line 1 column 4 (char 3)"),
            ("[1 2]", "Expecting ',' delimiter: line 1 column 4 (char 3)"),
            ("\"abc", "Unterminated string starting at: line 1 column 1 (char 0)"),
            ("\"a\tb\"", "Invalid control character at: line 1 column 3 (char 2)"),
            ("\"\\x\"", "Invalid \\escape: line 1 column 2 (char 1)"),
            ("\"\\u12\"", "Invalid \\uXXXX escape: line 1 column 3 (char 2)"),
            ("1 2", "Extra data: line 1 column 3 (char 2)"),
            (
                "\u{feff}1",
                "Unexpected UTF-8 BOM (decode using utf-8-sig): line 1 column 1 (char 0)",
            ),
            (
                "{1:2}",
                "Expecting property name enclosed in double quotes: line 1 column 2 (char 1)",
            ),
            ("nan", "Expecting value: line 1 column 1 (char 0)"),
            ("01", "Extra data: line 1 column 2 (char 1)"),
            ("1.", "Extra data: line 1 column 2 (char 1)"),
            ("-", "Expecting value: line 1 column 1 (char 0)"),
            ("{\"a\":1 \"b\":2}", "Expecting ',' delimiter: line 1 column 8 (char 7)"),
            ("{\"a\" 1}", "Expecting ':' delimiter: line 1 column 6 (char 5)"),
            ("tru", "Expecting value: line 1 column 1 (char 0)"),
            ("[", "Expecting value: line 1 column 2 (char 1)"),
            ("[1,", "Expecting value: line 1 column 4 (char 3)"),
            (
                "{\"a\":1,",
                "Expecting property name enclosed in double quotes: line 1 column 8 (char 7)",
            ),
            ("{\"a\":1}\n\n x", "Extra data: line 3 column 2 (char 10)"),
            ("\u{c}1", "Expecting value: line 1 column 1 (char 0)"),
            ("+1", "Expecting value: line 1 column 1 (char 0)"),
            (".5", "Expecting value: line 1 column 1 (char 0)"),
            ("\"\u{1f}\"", "Invalid control character at: line 1 column 2 (char 1)"),
            ("[1]]", "Extra data: line 1 column 4 (char 3)"),
            ("{\"a\":{\"b\":[}}", "Expecting value: line 1 column 12 (char 11)"),
            ("\n\n[1,\n 2,\n x]", "Expecting value: line 5 column 2 (char 11)"),
        ] {
            assert_eq!(error(text), message, "{text:?}");
        }
    }

    #[test]
    fn nesting_too_deep_is_an_error() {
        let work = || {
            let deep = |open: &str, close: &str, depth: usize| format!("{}{}", open.repeat(depth), close.repeat(depth));
            assert!(loads(&deep("[", "]", RECURSION_LIMIT - 1)).is_ok());
            let failure = loads(&deep("[", "]", RECURSION_LIMIT)).unwrap_err();
            assert_eq!(failure.kind, "RecursionError");
            assert_eq!(
                failure.message,
                "maximum recursion depth exceeded while decoding a JSON array from a unicode string"
            );
            let failure = loads(&format!("{}1", "{\"a\":".repeat(RECURSION_LIMIT))).unwrap_err();
            assert_eq!(
                failure.message,
                "maximum recursion depth exceeded while decoding a JSON object from a unicode string"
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
