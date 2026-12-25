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

//! Parameter types of the design format: their names, the values they take, and the text a value has in a
//! launch file.

use std::fmt;
use std::sync::OnceLock;

use regex::Regex;

use crate::pyfmt;
use crate::value::Value;
use crate::yaml::{self, DumpOptions, Flavor, RootKind};

pub const STRING_TYPES: [&str; 2] = ["string", "str"];
pub const BOOL_TYPES: [&str; 2] = ["bool", "boolean"];
pub const INTEGER_TYPES: [&str; 12] = [
    "int", "integer", "int8", "int16", "int32", "int64", "uint8", "uint16", "uint32", "uint64", "short", "long",
];
pub const FLOAT_TYPES: [&str; 4] = ["float", "double", "float32", "float64"];
pub const ARRAY_TYPES: [&str; 5] = ["array", "string_array", "bool_array", "int_array", "double_array"];
pub const PATH_TYPES: [&str; 1] = ["directory"];

/// Text of a type name without surrounding whitespace, in lower case.
///
/// A name that is no string is read from its text; `Value::Null` is no name. A caller with an
/// `Option<&str>` passes `&Value::from(name)`.
pub fn normalize_type_name(type_name: &Value) -> Option<String> {
    match type_name {
        Value::Null => None,
        Value::Str(text) => Some(pyfmt::strip(text).to_lowercase()),
        other => Some(pyfmt::strip(&other.py_str()).to_lowercase()),
    }
}

pub fn is_supported_parameter_type(type_name: Option<&str>) -> bool {
    type_name.is_some_and(|name| {
        STRING_TYPES.contains(&name)
            || BOOL_TYPES.contains(&name)
            || INTEGER_TYPES.contains(&name)
            || FLOAT_TYPES.contains(&name)
            || ARRAY_TYPES.contains(&name)
            || PATH_TYPES.contains(&name)
    })
}

pub fn is_numeric_type(type_name: Option<&str>) -> bool {
    type_name.is_some_and(|name| INTEGER_TYPES.contains(&name) || FLOAT_TYPES.contains(&name))
}

pub fn is_integer_type(type_name: Option<&str>) -> bool {
    type_name.is_some_and(|name| INTEGER_TYPES.contains(&name))
}

/// The exception Python raised for a value that is no number of its type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NumericErrorKind {
    /// `ValueError`: the fault a caller reports as a fault of the design.
    Value,
    /// `OverflowError`: an infinite number for an integer type.
    Overflow,
    /// `decimal.InvalidOperation`: a signaling NaN for an integer type.
    InvalidOperation,
    /// The integer does not fit in 64 bits; Python has an integer for it.
    Range,
}

/// A value that is no number of its type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NumericError {
    pub kind: NumericErrorKind,
    pub message: String,
}

impl NumericError {
    fn value(message: String) -> Self {
        NumericError {
            kind: NumericErrorKind::Value,
            message,
        }
    }

    fn range(value: &Value, type_name: &str) -> Self {
        NumericError {
            kind: NumericErrorKind::Range,
            message: format!(
                "Value '{}' for type '{type_name}' does not fit in 64 bits",
                value.py_str()
            ),
        }
    }

    /// True for the fault a caller reports as a fault of the design; any other one is unexpected.
    pub fn is_value_error(&self) -> bool {
        self.kind == NumericErrorKind::Value
    }
}

impl fmt::Display for NumericError {
    /// The text of the exception.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for NumericError {}

/// Largest exponent of a number of `decimal`, and the smallest one a digit can stand at.
const DECIMAL_EMAX: i128 = 999_999_999_999_999_999;
const DECIMAL_ETINY: i128 = -1_999_999_999_999_999_997;

/// A number as `decimal.Decimal` reads it from text.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Decimal {
    /// `digits` without leading zeros, empty for zero, times ten to the power of `exponent`.
    Finite {
        negative: bool,
        digits: String,
        exponent: i128,
    },
    Infinity {
        negative: bool,
    },
    Nan {
        signaling: bool,
    },
}

impl Decimal {
    /// `Decimal(text)`; None where it raises `InvalidOperation`.
    fn parse(text: &str) -> Option<Decimal> {
        // Underscores group digits anywhere, and a digit of any script is a digit.
        let mut ascii = String::with_capacity(text.len());
        for c in pyfmt::strip(text).chars() {
            match c {
                '_' => {}
                '\0' => return None,
                c if c.is_ascii() => ascii.push(c.to_ascii_lowercase()),
                c => ascii.push(char::from_digit(pyfmt::decimal_digit(c)?, 10)?),
            }
        }
        let (negative, body) = match ascii.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, ascii.strip_prefix('+').unwrap_or(&ascii)),
        };
        if let Some(payload) = body.strip_prefix("nan") {
            return payload
                .bytes()
                .all(|b| b.is_ascii_digit())
                .then_some(Decimal::Nan { signaling: false });
        }
        if let Some(payload) = body.strip_prefix("snan") {
            return payload
                .bytes()
                .all(|b| b.is_ascii_digit())
                .then_some(Decimal::Nan { signaling: true });
        }
        if body.starts_with("inf") {
            return matches!(body, "inf" | "infinity").then_some(Decimal::Infinity { negative });
        }
        let (coefficient, exponent) = match body.split_once('e') {
            Some((coefficient, exponent)) => {
                let unsigned = exponent.strip_prefix(['+', '-']).unwrap_or(exponent);
                if unsigned.is_empty() || !unsigned.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                // An exponent is read into 64 bits.
                (coefficient, i128::from(exponent.parse::<i64>().ok()?))
            }
            None => (body, 0),
        };
        let (integer, fraction) = coefficient.split_once('.').unwrap_or((coefficient, ""));
        if integer.len() + fraction.len() == 0 || !integer.bytes().chain(fraction.bytes()).all(|b| b.is_ascii_digit()) {
            return None;
        }
        let digits = format!("{integer}{fraction}").trim_start_matches('0').to_string();
        let exponent = exponent - fraction.len() as i128;
        // A zero counts as one digit.
        let adjusted = exponent + digits.len().max(1) as i128 - 1;
        if adjusted > DECIMAL_EMAX || exponent < DECIMAL_ETINY {
            return None;
        }
        Some(Decimal::Finite {
            negative,
            digits,
            exponent,
        })
    }

    /// Whether the number equals itself rounded to an integer; a NaN equals nothing.
    fn is_integral(&self) -> bool {
        match self {
            Decimal::Finite { digits, exponent, .. } => {
                // Digits below the point: all of them zero.
                let below = usize::try_from(-*exponent).unwrap_or(0);
                below == 0
                    || digits
                        .len()
                        .checked_sub(below)
                        .map_or(digits.is_empty(), |at| !digits[at..].contains(|c| c != '0'))
            }
            Decimal::Infinity { .. } => true,
            Decimal::Nan { .. } => false,
        }
    }

    /// `int(decimal)` of a finite number that is integral; None for one outside 64 bits.
    fn to_i64(&self) -> Option<i64> {
        let Decimal::Finite {
            negative,
            digits,
            exponent,
        } = self
        else {
            return None;
        };
        let below = usize::try_from(-*exponent).unwrap_or(0);
        let digits = &digits[..digits.len().saturating_sub(below)];
        if digits.is_empty() {
            return Some(0);
        }
        // Nineteen digits hold every 64-bit integer.
        let zeros = u32::try_from((*exponent).max(0)).ok().filter(|zeros| *zeros < 19)?;
        let magnitude = digits.parse::<i128>().ok()?.checked_mul(10i128.pow(zeros))?;
        i64::try_from(if *negative { -magnitude } else { magnitude }).ok()
    }

    /// `float(decimal)`; None for a signaling NaN.
    fn to_f64(&self) -> Option<f64> {
        match self {
            Decimal::Finite {
                negative,
                digits,
                exponent,
            } => {
                let sign = if *negative { -1.0 } else { 1.0 };
                let adjusted = *exponent + digits.len() as i128 - 1;
                let magnitude = if digits.is_empty() || adjusted < -400 {
                    0.0
                } else if adjusted > 400 {
                    f64::INFINITY
                } else {
                    format!("{digits}e{exponent}").parse::<f64>().unwrap_or(f64::NAN)
                };
                Some(sign * magnitude)
            }
            Decimal::Infinity { negative } => Some(if *negative { f64::NEG_INFINITY } else { f64::INFINITY }),
            Decimal::Nan { signaling: false } => Some(f64::NAN),
            Decimal::Nan { signaling: true } => None,
        }
    }
}

/// Coerce numeric strings to numbers for numeric parameter types.
///
/// A null and a value of a type that is no numeric one are returned as they are. The error states a value
/// that cannot be coerced; see `NumericErrorKind` for the faults that are no fault of the design.
pub fn coerce_numeric_value(value: &Value, type_name: Option<&str>) -> Result<Value, NumericError> {
    let Some(type_name) = type_name.filter(|_| !value.is_null() && is_numeric_type(type_name)) else {
        return Ok(value.clone());
    };
    let integer = is_integer_type(Some(type_name));
    let invalid = || {
        NumericError::value(format!(
            "Invalid numeric value '{}' for type '{type_name}'",
            value.py_str()
        ))
    };
    let non_integral = || {
        NumericError::value(format!(
            "Non-integral value '{}' for type '{type_name}'",
            value.py_str()
        ))
    };
    match value {
        Value::Int(number) if integer => Ok(Value::Int(*number)),
        Value::Int(number) => Ok(Value::Float(*number as f64)),
        Value::Float(number) if integer => {
            if !number.is_finite() || number.fract() != 0.0 {
                return Err(non_integral());
            }
            // 2^63: the first float above the 64-bit integers.
            if !(-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(number) {
                return Err(NumericError::range(value, type_name));
            }
            Ok(Value::Int(*number as i64))
        }
        Value::Float(number) => Ok(Value::Float(*number)),
        Value::Str(text) => {
            if pyfmt::strip(text).is_empty() {
                return Err(NumericError::value(format!(
                    "Empty numeric value for type '{type_name}'"
                )));
            }
            let decimal = Decimal::parse(text).ok_or_else(invalid)?;
            if !integer {
                return decimal
                    .to_f64()
                    .map(Value::Float)
                    .ok_or_else(|| NumericError::value("cannot convert signaling NaN to float".to_string()));
            }
            match decimal {
                Decimal::Nan { signaling: true } => Err(NumericError {
                    kind: NumericErrorKind::InvalidOperation,
                    message: "[<class 'decimal.InvalidOperation'>]".to_string(),
                }),
                Decimal::Infinity { .. } => Err(NumericError {
                    kind: NumericErrorKind::Overflow,
                    message: "cannot convert Infinity to integer".to_string(),
                }),
                _ if !decimal.is_integral() => Err(non_integral()),
                _ => decimal
                    .to_i64()
                    .map(Value::Int)
                    .ok_or_else(|| NumericError::range(value, type_name)),
            }
        }
        _ => Err(invalid()),
    }
}

/// Decimal text of a float that YAML reads back as the same float.
pub fn float_text(value: f64) -> String {
    if value.is_nan() {
        return ".nan".to_string();
    }
    if value.is_infinite() {
        return if value > 0.0 { ".inf" } else { "-.inf" }.to_string();
    }
    // The digits of the shortest text that reads back as the float, written without an exponent.
    let repr = pyfmt::float_repr(value);
    let (sign, unsigned) = match repr.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", repr.as_str()),
    };
    let Some((mantissa, exponent)) = unsigned.split_once('e') else {
        return repr;
    };
    let (integer, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = format!("{integer}{fraction}");
    let exponent = exponent.parse::<i64>().unwrap_or(0) - fraction.len() as i64;
    // Place of the point, counted from the first digit.
    let point = digits.len() as i64 + exponent;
    if exponent >= 0 {
        format!("{sign}{digits}{}.0", "0".repeat(exponent as usize))
    } else if point > 0 {
        format!("{sign}{}.{}", &digits[..point as usize], &digits[point as usize..])
    } else {
        format!("{sign}0.{}{digits}", "0".repeat(-point as usize))
    }
}

/// Text of a scalar value that YAML reads back as the same bool or number.
pub fn scalar_text(value: &Value) -> String {
    match value {
        Value::Bool(true) => "true".to_string(),
        Value::Bool(false) => "false".to_string(),
        Value::Float(number) => float_text(*number),
        other => other.py_str(),
    }
}

/// A float in exponent notation; includes the forms YAML 1.1 reads as a string (1e-3, 1.5e3).
///
/// As `$` of Python, the end is also before a final line break.
pub fn exponent_float() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| Regex::new(r"^[-+]?(?:[0-9]+\.?[0-9]*|\.[0-9]+)[eE][-+]?[0-9]+\n?\z").expect("pattern"))
}

/// Canonical ROS 2 name of a declared parameter type; None when no type is declared.
pub fn canonical_type_name(type_name: &Value) -> Option<String> {
    let normalized = normalize_type_name(type_name).filter(|name| !name.is_empty())?;
    let canonical = match normalized.as_str() {
        name if STRING_TYPES.contains(&name) || PATH_TYPES.contains(&name) => "string",
        name if BOOL_TYPES.contains(&name) => "bool",
        name if INTEGER_TYPES.contains(&name) => "int",
        name if FLOAT_TYPES.contains(&name) => "double",
        _ => return Some(normalized),
    };
    Some(canonical.to_string())
}

/// Whether text holds a substitution still to be resolved.
pub fn has_substitution(text: &str) -> bool {
    text.contains("$(") || text.contains("${")
}

/// Text with every outermost substitution replaced by a plain scalar, so its YAML structure is the one around
/// the substitutions; an unclosed substitution runs to the end.
pub fn blank_substitutions(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let opening = chars
            .get(i + 1)
            .copied()
            .filter(|next| chars[i] == '$' && matches!(next, '(' | '{'));
        if let Some(opening) = opening {
            let closing = if opening == '(' { ')' } else { '}' };
            let mut depth = 0;
            let mut j = i + 1;
            while j < chars.len() {
                if chars[j] == opening {
                    depth += 1;
                } else if chars[j] == closing {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                j += 1;
            }
            out.push('_');
            i = j + 1;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

/// What `yaml.safe_load` gives for a text.
enum Loaded {
    Value(Value),
    /// A date or a time: a value of its own in Python, equal to no text.
    Timestamp,
    /// The text is no YAML, or holds a scalar that is no value of its type.
    Fault,
}

fn safe_load(text: &str) -> Loaded {
    match yaml::load(text, Flavor::Safe) {
        // The YAML module gives a date as the text it is written as.
        Ok(Value::Str(_)) if yaml::loads_timestamp(text) => Loaded::Timestamp,
        Ok(value) => Loaded::Value(value),
        Err(_) => Loaded::Fault,
    }
}

/// Value and type of a string without a declared type, as launch reads it.
///
/// A bool or number is returned as such, a float also in the exponent notation YAML reads as text, and text
/// that YAML reads as itself, as null or as a mapping is a string. Text that is a mapping around its
/// substitutions is a string too, since a parameter is never a map. Other text holding a substitution, or
/// reading as a sequence, has no type until launch.
pub fn read_untyped_text(text: &str) -> (Value, Option<&'static str>) {
    let unread = |data_type| (Value::Str(text.to_string()), data_type);
    if has_substitution(text) {
        // Only the shape of the document is asked for: no value is made of it.
        return match yaml::root_kind(&blank_substitutions(text)) {
            Ok(Some(RootKind::Mapping)) => unread(Some("string")),
            _ => unread(None),
        };
    }
    match safe_load(text) {
        Loaded::Fault => unread(Some("string")),
        Loaded::Timestamp => unread(None),
        Loaded::Value(parsed) => match parsed {
            Value::Bool(_) => (parsed, Some("bool")),
            Value::Int(_) => (parsed, Some("int")),
            Value::Float(_) => (parsed, Some("double")),
            Value::Str(parsed) if exponent_float().is_match(pyfmt::strip(&parsed)) => {
                // The pattern holds what `float` reads.
                (
                    Value::Float(pyfmt::parse_float(&parsed).unwrap_or(f64::NAN)),
                    Some("double"),
                )
            }
            Value::Str(parsed) if parsed != text => unread(None),
            Value::List(_) => unread(None),
            Value::Null | Value::Str(_) | Value::Map(_) => unread(Some("string")),
        },
    }
}

/// Value in the form of its type: text for a string, floats for a double array.
pub fn typed_parameter_value(value: &Value, data_type: Option<&str>) -> Value {
    match (data_type, value) {
        (Some("string"), Value::Bool(_) | Value::Int(_) | Value::Float(_)) => Value::Str(scalar_text(value)),
        (Some("double_array"), Value::List(items)) => Value::List(
            items
                .iter()
                .map(|item| match item {
                    Value::Int(number) => Value::Float(*number as f64),
                    other => other.clone(),
                })
                .collect(),
        ),
        _ => value.clone(),
    }
}

/// Whether a launch XML parameter needs `type="str"` to stay the string it is.
///
/// True for a string-typed value that YAML would read as another type, and for one whose text is only known
/// after a launch-time substitution.
pub fn is_launch_text(value: &Value, data_type: Option<&str>) -> bool {
    if data_type != Some("string") {
        return false;
    }
    let Value::Str(text) = typed_parameter_value(value, data_type) else {
        return false;
    };
    if has_substitution(&text) {
        return true;
    }
    !matches!(safe_load(&text), Loaded::Value(Value::Str(parsed)) if parsed == text)
}

/// A list as a YAML flow sequence on one line.
fn flow_sequence(items: &Value) -> String {
    let options = DumpOptions {
        default_flow_style: true,
        width: 1_000_000_000,
        ..DumpOptions::default()
    };
    pyfmt::strip(&yaml::dump(items, &options)).to_string()
}

fn single_quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// Serialize a parameter value for a launch XML `value` attribute.
///
/// The XML frontend reads the attribute as YAML unless the parameter carries `type="str"`. A string-typed
/// value is emitted verbatim; see `is_launch_text`. A string without a type that reads as YAML null (`null`,
/// `~`, empty) is single-quoted so it stays a string. Lists are YAML flow sequences.
pub fn to_launch_param_attr(value: &Value, data_type: Option<&str>) -> String {
    match typed_parameter_value(value, data_type) {
        list @ Value::List(_) => flow_sequence(&list),
        Value::Str(text) => {
            if data_type != Some("string") && matches!(safe_load(&text), Loaded::Value(Value::Null)) {
                single_quoted(&text)
            } else {
                text
            }
        }
        other => scalar_text(&other),
    }
}

/// Serialize a value for the `value` attribute of a launch XML `<set_parameter>`.
///
/// `<set_parameter>` has no `type` attribute and its value is read as YAML, so a string that would read as
/// another type is single-quoted.
pub fn to_set_parameter_attr(value: &Value, data_type: Option<&str>) -> String {
    if is_launch_text(value, data_type) {
        return single_quoted(&typed_parameter_value(value, data_type).py_str());
    }
    to_launch_param_attr(value, data_type)
}

/// Launch XML attribute text in which every substitution of `text` reads as written.
pub fn escape_launch_substitutions(text: &str) -> String {
    text.replace('\\', "\\\\").replace("$(", "\\$(")
}

/// Serialize a value for the `value` attribute of a launch XML `<arg>`.
pub fn to_launch_arg_attr(value: &Value) -> String {
    match value {
        Value::List(_) => flow_sequence(value),
        other => scalar_text(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{vlist, vmap};

    const YAML_MISREAD: [&str; 10] = [
        "123",
        "off",
        "1.10",
        "012",
        "1:30",
        "2026-01-02",
        "null",
        "",
        "[a, b]",
        "it's: x",
    ];

    fn safe(text: &str) -> Value {
        yaml::load(text, Flavor::Safe).expect("yaml")
    }

    #[test]
    fn test_string_misread_by_yaml_is_marked_as_text() {
        for text in YAML_MISREAD {
            assert!(is_launch_text(&Value::from(text), Some("string")), "{text:?}");
            assert_eq!(to_launch_param_attr(&Value::from(text), Some("string")), text);
        }
    }

    #[test]
    fn test_plain_string_needs_no_mark() {
        assert!(!is_launch_text(&Value::from("base_link"), Some("string")));
        assert!(!is_launch_text(
            &Value::from("/map/pointcloud_map_loader"),
            Some("string")
        ));
    }

    #[test]
    fn test_string_with_substitution_is_marked_as_text() {
        assert!(is_launch_text(&Value::from("$(var vehicle_id)"), Some("string")));
    }

    #[test]
    fn test_other_types_are_never_text() {
        assert!(!is_launch_text(&Value::from("$(var rate)"), Some("double")));
        assert!(!is_launch_text(&Value::from("$(var anything)"), None));
        assert!(!is_launch_text(&vlist!["123"], Some("string_array")));
    }

    #[test]
    fn test_native_value_of_string_type_is_emitted_as_text() {
        assert_eq!(to_launch_param_attr(&Value::Int(123), Some("string")), "123");
        assert!(is_launch_text(&Value::Int(123), Some("string")));
    }

    #[test]
    fn test_double_array_elements_are_all_floats() {
        let mixed = safe(&to_launch_param_attr(&vlist![1i64, 2.5], Some("double_array")));
        assert_eq!(mixed, vlist![1.0, 2.5]);
        let integers = safe(&to_launch_param_attr(&vlist![1i64, 2i64], Some("double_array")));
        assert!(integers.items().len() == 2 && integers.items().iter().all(Value::is_float));
    }

    #[test]
    fn test_string_array_elements_stay_strings() {
        let value = vlist!["123", "off", "a, b"];
        let read = safe(&to_launch_param_attr(&value, Some("string_array")));
        assert!(read.items().iter().all(Value::is_str));
        assert_eq!(read, value);
    }

    #[test]
    fn test_launch_arg_text() {
        assert_eq!(to_launch_arg_attr(&Value::Bool(true)), "true");
        assert_eq!(to_launch_arg_attr(&Value::Float(1e-05)), "0.00001");
        assert_eq!(to_launch_arg_attr(&Value::from("off")), "off");
        assert_eq!(safe(&to_launch_arg_attr(&vlist!["a", "b"])), vlist!["a", "b"]);
    }

    #[test]
    fn test_untyped_text_is_read_as_launch_reads_it() {
        let text = |text: &str| Value::from(text);
        for (input, value, data_type) in [
            ("true", Value::Bool(true), Some("bool")),
            ("off", Value::Bool(false), Some("bool")),
            ("-1.1", Value::Float(-1.1), Some("double")),
            ("012", Value::Int(10), Some("int")),
            ("base_link", text("base_link"), Some("string")),
            ("", text(""), Some("string")),
            ("null", text("null"), Some("string")),
            ("$(var x)", text("$(var x)"), None),
            ("${input a}", text("${input a}"), None),
            ("[a, b]", text("[a, b]"), None),
            ("{a: \"\"}", text("{a: \"\"}"), Some("string")),
            ("{a: $(var x)}", text("{a: $(var x)}"), Some("string")),
            ("a: ${input b}", text("a: ${input b}"), Some("string")),
            ("[a, $(var x)]", text("[a, $(var x)]"), None),
            (
                "$(eval \"{'a': 1}['$(var k)']\")",
                text("$(eval \"{'a': 1}['$(var k)']\")"),
                None,
            ),
            ("${input a: b}", text("${input a: b}"), None),
            (
                "{d: 2024-13-01, u: $(var u)}",
                text("{d: 2024-13-01, u: $(var u)}"),
                Some("string"),
            ),
            ("[2024-02-30, $(var x)]", text("[2024-02-30, $(var x)]"), None),
            ("2024-13-01", text("2024-13-01"), Some("string")),
        ] {
            let (read, read_type) = read_untyped_text(input);
            assert_eq!((&read, read_type), (&value, data_type), "{input:?}");
            // Equal values of two types are told apart: `1` is no `1.0` and no `True`.
            assert_eq!(read.py_type_name(), value.py_type_name(), "{input:?}");
        }
    }

    #[test]
    fn test_escaped_text_keeps_its_backslashes() {
        assert_eq!(escape_launch_substitutions(r"^\d+$(var a)"), r"^\\d+\$(var a)");
    }

    /// The loader of design files reads the pattern `exponent_float` as a float.
    #[test]
    fn test_plain_exponent_notation_is_a_float_and_quoted_is_text() {
        let text = "plain: 1e-8\nno_sign: 1.5e3\nupper: -2E+3\nquoted: \"1e-8\"\nword: v1e5\nlisted: [1e-3, 2.0]\n";
        let data = yaml::load(text, Flavor::Design).expect("yaml");
        let expected = vmap! {
            "plain" => 1e-08,
            "no_sign" => 1500.0,
            "upper" => -2000.0,
            "quoted" => "1e-8",
            "word" => "v1e5",
            "listed" => vlist![0.001, 2.0],
        };
        assert_eq!(data, expected);
        assert_eq!(data.py_repr(), expected.py_repr());
    }

    #[test]
    fn test_untyped_exponent_text_is_a_float() {
        assert_eq!(read_untyped_text("1e-3"), (Value::Float(0.001), Some("double")));
        assert_eq!(read_untyped_text("1.5e3"), (Value::Float(1500.0), Some("double")));
        assert_eq!(read_untyped_text("v1e5"), (Value::from("v1e5"), Some("string")));
        assert!(exponent_float().is_match("1e-3\n"));
        assert!(!exponent_float().is_match("1e-3\n\n"));
    }

    #[test]
    fn a_date_is_no_text_and_an_impossible_one_is_a_string() {
        assert_eq!(read_untyped_text("2026-01-02"), (Value::from("2026-01-02"), None));
        assert_eq!(
            read_untyped_text("2024-01-31 10:00:00 +9"),
            (Value::from("2024-01-31 10:00:00 +9"), None)
        );
        assert_eq!(
            read_untyped_text("2023-02-29"),
            (Value::from("2023-02-29"), Some("string"))
        );
        assert_eq!(
            read_untyped_text("2024-01-31 24:00:00"),
            (Value::from("2024-01-31 24:00:00"), Some("string"))
        );
        assert!(is_launch_text(&Value::from("2023-02-29"), Some("string")));
        assert_eq!(
            to_set_parameter_attr(&Value::from("2026-01-02"), Some("string")),
            "'2026-01-02'"
        );
    }

    #[test]
    fn type_names_are_normalized() {
        assert_eq!(normalize_type_name(&Value::Null), None);
        assert_eq!(
            normalize_type_name(&Value::from("  Int32\t")),
            Some("int32".to_string())
        );
        assert_eq!(normalize_type_name(&Value::Bool(true)), Some("true".to_string()));
        assert_eq!(
            canonical_type_name(&Value::from(" Directory ")),
            Some("string".to_string())
        );
        assert_eq!(canonical_type_name(&Value::from("UINT8")), Some("int".to_string()));
        assert_eq!(canonical_type_name(&Value::from("float32")), Some("double".to_string()));
        assert_eq!(
            canonical_type_name(&Value::from("double_array")),
            Some("double_array".to_string())
        );
        assert_eq!(
            canonical_type_name(&Value::from(Some("vector"))),
            Some("vector".to_string())
        );
        assert_eq!(canonical_type_name(&Value::from("  ")), None);
        assert_eq!(canonical_type_name(&Value::from(None::<&str>)), None);
        assert!(is_supported_parameter_type(Some("string_array")));
        assert!(!is_supported_parameter_type(Some("")));
        assert!(!is_supported_parameter_type(None));
        assert!(is_numeric_type(Some("float")) && !is_integer_type(Some("float")));
        assert!(is_integer_type(Some("long")) && !is_numeric_type(Some("bool")));
    }

    #[test]
    fn numbers_are_coerced_to_their_type() {
        let coerce = |value: Value, type_name: &str| coerce_numeric_value(&value, Some(type_name));
        assert_eq!(coerce(Value::from(" 12 "), "int"), Ok(Value::Int(12)));
        assert_eq!(coerce(Value::from("1e3"), "int64"), Ok(Value::Int(1000)));
        assert_eq!(coerce(Value::from("12300e-2"), "int"), Ok(Value::Int(123)));
        assert_eq!(coerce(Value::from("-0.0"), "int"), Ok(Value::Int(0)));
        assert!(matches!(coerce(Value::from("1.5"), "double"), Ok(Value::Float(number)) if number == 1.5));
        assert!(matches!(coerce(Value::Int(2), "float"), Ok(Value::Float(number)) if number == 2.0));
        assert!(matches!(coerce(Value::Float(3.0), "uint8"), Ok(Value::Int(3))));
        assert!(matches!(coerce(Value::from("nan"), "double"), Ok(Value::Float(number)) if number.is_nan()));
        assert_eq!(coerce(Value::from("abc"), "string"), Ok(Value::from("abc")));
        assert_eq!(coerce_numeric_value(&Value::from("abc"), None), Ok(Value::from("abc")));
        assert_eq!(coerce(Value::Null, "int"), Ok(Value::Null));

        let message = |value: Value, type_name: &str| {
            let error = coerce(value, type_name).unwrap_err();
            assert!(error.is_value_error());
            error.to_string()
        };
        assert_eq!(
            message(Value::Bool(true), "int"),
            "Invalid numeric value 'True' for type 'int'"
        );
        assert_eq!(
            message(Value::Float(1.5), "int"),
            "Non-integral value '1.5' for type 'int'"
        );
        assert_eq!(
            message(Value::from("1.5"), "int32"),
            "Non-integral value '1.5' for type 'int32'"
        );
        assert_eq!(
            message(Value::from("nan"), "int"),
            "Non-integral value 'nan' for type 'int'"
        );
        assert_eq!(
            message(Value::from(" "), "double"),
            "Empty numeric value for type 'double'"
        );
        assert_eq!(
            message(Value::from("1,5"), "double"),
            "Invalid numeric value '1,5' for type 'double'"
        );
        assert_eq!(
            message(vlist![1i64], "double"),
            "Invalid numeric value '[1]' for type 'double'"
        );
        assert_eq!(
            message(Value::from("sNaN"), "double"),
            "cannot convert signaling NaN to float"
        );

        let kind = |value: &str| coerce(Value::from(value), "int").unwrap_err().kind;
        assert_eq!(kind("inf"), NumericErrorKind::Overflow);
        assert_eq!(kind("snan"), NumericErrorKind::InvalidOperation);
        assert_eq!(kind("9223372036854775808"), NumericErrorKind::Range);
        assert_eq!(
            coerce(Value::from("-9223372036854775808"), "int"),
            Ok(Value::Int(i64::MIN))
        );
    }

    #[test]
    fn decimals_are_read_as_python_reads_them() {
        for text in [
            "1__0_",
            "_1",
            "\u{ff11}\u{ff12}",
            ".5",
            "5.",
            "1e999999999999999999",
            "0.1e1000000000000000000",
        ] {
            assert!(Decimal::parse(text).is_some(), "{text:?}");
        }
        for text in [
            ".",
            "",
            "+",
            "1e",
            "e5",
            "+-1",
            "0x10",
            "1 2",
            "inf1",
            "1\u{0}2",
            "1e1000000000000000000",
        ] {
            assert!(Decimal::parse(text).is_none(), "{text:?}");
        }
        assert_eq!(Decimal::parse("1e-1999999999999999998"), None);
        assert_eq!(Decimal::parse("0e1000000000000000000"), None);
        assert_eq!(Decimal::parse("i_nf"), Some(Decimal::Infinity { negative: false }));
        assert_eq!(Decimal::parse("-NaN12"), Some(Decimal::Nan { signaling: false }));
    }

    #[test]
    fn floats_are_written_without_an_exponent() {
        for (value, text) in [
            (1.0, "1.0"),
            (-0.0, "-0.0"),
            (1e-05, "0.00001"),
            (1.5e-07, "0.00000015"),
            (1e16, "10000000000000000.0"),
            (1.5e16, "15000000000000000.0"),
            (1e22, "10000000000000000000000.0"),
            (123456.789, "123456.789"),
            (f64::INFINITY, ".inf"),
            (f64::NEG_INFINITY, "-.inf"),
            (f64::NAN, ".nan"),
        ] {
            assert_eq!(float_text(value), text);
        }
        assert_eq!(scalar_text(&Value::Bool(false)), "false");
        assert_eq!(scalar_text(&Value::Null), "None");
        assert_eq!(scalar_text(&Value::Int(-3)), "-3");
        assert_eq!(scalar_text(&vlist!["a", 1i64]), "['a', 1]");
    }

    #[test]
    fn substitutions_are_blanked_to_their_closing_bracket() {
        assert!(has_substitution("a $(var x)") && has_substitution("${a}") && !has_substitution("$x (a) {b}"));
        assert_eq!(blank_substitutions("{a: $(var x)}"), "{a: _}");
        assert_eq!(blank_substitutions("$(eval \"{'a': 1}['$(var k)']\")"), "_");
        assert_eq!(blank_substitutions("${a {b} c}d$"), "_d$");
        assert_eq!(blank_substitutions("[a, $(var x"), "[a, _");
        assert_eq!(blank_substitutions("$(a ${b)} c)"), "_} c)");
    }

    #[test]
    fn launch_attributes_keep_strings_strings() {
        assert_eq!(to_launch_param_attr(&Value::from("null"), None), "'null'");
        assert_eq!(to_launch_param_attr(&Value::from(""), None), "''");
        assert_eq!(to_launch_param_attr(&Value::from("~"), None), "'~'");
        assert_eq!(to_launch_param_attr(&Value::from("[a, b"), None), "[a, b");
        assert_eq!(to_launch_param_attr(&Value::Float(0.5), Some("double")), "0.5");
        assert_eq!(to_launch_param_attr(&vlist![1i64, 2i64], Some("int_array")), "[1, 2]");
        assert_eq!(
            to_set_parameter_attr(&Value::from("it's: x"), Some("string")),
            "'it''s: x'"
        );
        assert_eq!(to_set_parameter_attr(&Value::Int(123), Some("string")), "'123'");
        assert_eq!(
            to_set_parameter_attr(&Value::from("base_link"), Some("string")),
            "base_link"
        );
        assert_eq!(to_set_parameter_attr(&Value::Bool(true), Some("bool")), "true");
        assert_eq!(
            typed_parameter_value(&vlist![1i64, true, "2"], Some("double_array")),
            vlist![1.0, true, "2"]
        );
    }
}
