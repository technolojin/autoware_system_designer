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

//! Quantities written as an integer or a number with a decimal suffix (k, M, G).

use std::fmt;

use crate::pyfmt;
use crate::value::Value;

/// Factor of each suffix.
pub const SCALE_SUFFIX: [(char, i64); 3] = [('k', 1_000), ('M', 1_000_000), ('G', 1_000_000_000)];

/// Why a value is no quantity; the variants are the exceptions Python raised for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuantityError {
    /// `IndexError`: the text is empty.
    Index,
    /// `ValueError`: the text is no number, or the number is NaN.
    Value(String),
    /// `OverflowError`: the number is infinite.
    Overflow(String),
    /// The integer does not fit in 64 bits; Python has an integer for it.
    Range(String),
}

impl fmt::Display for QuantityError {
    /// The text of the exception.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            QuantityError::Index => f.write_str("string index out of range"),
            QuantityError::Value(message) | QuantityError::Overflow(message) | QuantityError::Range(message) => {
                f.write_str(message)
            }
        }
    }
}

impl std::error::Error for QuantityError {}

/// `round(x)` of a float to an integer.
fn round(x: f64) -> Result<i64, QuantityError> {
    if x.is_nan() {
        return Err(QuantityError::Value("cannot convert float NaN to integer".to_string()));
    }
    if x.is_infinite() {
        return Err(QuantityError::Overflow(
            "cannot convert float infinity to integer".to_string(),
        ));
    }
    // 2^63: the first float above the 64-bit integers.
    if !(-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&x) {
        return Err(QuantityError::Range(format!(
            "{} does not fit in 64 bits",
            pyfmt::float_repr(x)
        )));
    }
    Ok(pyfmt::round_half_even(x))
}

fn float(text: &str) -> Result<f64, QuantityError> {
    pyfmt::parse_float(text)
        .ok_or_else(|| QuantityError::Value(format!("could not convert string to float: {}", pyfmt::str_repr(text))))
}

/// Integer of a quantity such as 1500, 500k or 2.4M; None for a null.
///
/// An integer is returned as it is and a bool as 0 or 1. Any other value is read from its text: a number,
/// with a suffix that scales it or without, rounded to an integer with a tie going to the even neighbour.
pub fn parse_scaled(value: &Value) -> Result<Option<i64>, QuantityError> {
    match value {
        Value::Null => return Ok(None),
        Value::Bool(flag) => return Ok(Some(i64::from(*flag))),
        Value::Int(integer) => return Ok(Some(*integer)),
        _ => {}
    }
    let text = value.py_str();
    let Some(last) = text.chars().next_back() else {
        return Err(QuantityError::Index);
    };
    match SCALE_SUFFIX.iter().find(|(suffix, _)| *suffix == last) {
        Some((_, scale)) => round(float(&text[..text.len() - last.len_utf8()])? * *scale as f64).map(Some),
        None => round(float(&text)?).map(Some),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantities_are_scaled_and_rounded() {
        assert_eq!(parse_scaled(&Value::Null), Ok(None));
        assert_eq!(parse_scaled(&Value::Int(1500)), Ok(Some(1500)));
        assert_eq!(parse_scaled(&Value::from("500k")), Ok(Some(500_000)));
        assert_eq!(parse_scaled(&Value::from("2.4M")), Ok(Some(2_400_000)));
        assert_eq!(parse_scaled(&Value::from("10G")), Ok(Some(10_000_000_000)));
        assert_eq!(parse_scaled(&Value::Float(2.5)), Ok(Some(2)));
        assert_eq!(parse_scaled(&Value::from("3.5")), Ok(Some(4)));
    }

    #[test]
    fn faults_read_as_the_python_exceptions() {
        assert_eq!(parse_scaled(&Value::from("")), Err(QuantityError::Index));
        assert_eq!(
            parse_scaled(&Value::from("")).unwrap_err().to_string(),
            "string index out of range"
        );
        assert_eq!(
            parse_scaled(&Value::from("fast")).unwrap_err().to_string(),
            "could not convert string to float: 'fast'"
        );
        assert_eq!(
            parse_scaled(&Value::from("k")).unwrap_err().to_string(),
            "could not convert string to float: ''"
        );
        assert_eq!(
            parse_scaled(&Value::from("nan")).unwrap_err().to_string(),
            "cannot convert float NaN to integer"
        );
        assert_eq!(
            parse_scaled(&Value::from("infk")).unwrap_err(),
            QuantityError::Overflow("cannot convert float infinity to integer".to_string())
        );
        assert!(matches!(
            parse_scaled(&Value::from("1e30")),
            Err(QuantityError::Range(_))
        ));
    }
}
