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

//! Operations of Python on the values of a description, each with the failure Python has for a value it does
//! not take: an E/E description is checked by no schema, so every value may be of any type.

use std::borrow::Cow;
use std::cmp::Ordering;

use awsd_base::Value;
use awsd_model::model::fields::{self, PyError};
use indexmap::IndexSet;

pub(crate) type PyResult<T> = std::result::Result<T, PyError>;

pub(crate) const NULL: &Value = &Value::Null;

/// A value as the key of a mapping or the member of a set; the failure of hashing a list or a mapping.
pub(crate) fn hashable(value: &Value) -> PyResult<&Value> {
    match value {
        Value::List(_) | Value::Map(_) => Err(PyError::new(
            "TypeError",
            format!("unhashable type: '{}'", value.py_type_name()),
        )),
        value => Ok(value),
    }
}

/// `d.get(key)` of a value known to be a mapping: a null for a missing key.
pub(crate) fn get<'a>(d: &'a Value, key: &str) -> &'a Value {
    d.get(key).unwrap_or(NULL)
}

/// `d.get(key, default)` of a value known to be a mapping.
pub(crate) fn get_or(d: &Value, key: &str, default: &str) -> Value {
    d.get(key).cloned().unwrap_or_else(|| Value::from(default))
}

/// The items `for item in value or []` visits: of a list its items, of a mapping its keys, of a string its
/// characters, and nothing of a value that is false.
pub(crate) fn items_or_empty(value: &Value) -> PyResult<Vec<Value>> {
    if value.truthy() {
        fields::iterate(value)
    } else {
        Ok(Vec::new())
    }
}

/// The items `for item in value or []` visits, without a copy of the items of a list.
pub(crate) fn seq_or_empty(value: &Value) -> PyResult<Cow<'_, [Value]>> {
    match value {
        Value::List(items) => Ok(Cow::Borrowed(items)),
        value => items_or_empty(value).map(Cow::Owned),
    }
}

/// The items `[*(value or [])]` takes into a list.
pub(crate) fn star_or_empty(value: &Value) -> PyResult<Cow<'_, [Value]>> {
    match value {
        Value::Bool(true) | Value::Int(_) | Value::Float(_) if value.truthy() => Err(PyError::new(
            "TypeError",
            format!("Value after * must be an iterable, not {}", value.py_type_name()),
        )),
        value => seq_or_empty(value),
    }
}

/// `value.get(key)`: a null for a missing key, and the failure of a value that is no mapping.
pub(crate) fn get_of<'a>(value: &'a Value, key: &str) -> PyResult<&'a Value> {
    fields::get_or_null(value, key)
}

/// Order of two numbers; None when one of them is NaN.
fn number_order(a: &Value, b: &Value) -> Option<Option<Ordering>> {
    fn integer(value: &Value) -> Option<i64> {
        match value {
            Value::Bool(flag) => Some(i64::from(*flag)),
            Value::Int(integer) => Some(*integer),
            _ => None,
        }
    }
    fn integer_float(integer: i64, float: f64) -> Option<Ordering> {
        if float.is_nan() {
            return None;
        }
        // 2^63 is the first float above every 64-bit integer.
        if float >= 9_223_372_036_854_775_808.0 {
            return Some(Ordering::Less);
        }
        if float < -9_223_372_036_854_775_808.0 {
            return Some(Ordering::Greater);
        }
        let whole = float.trunc();
        match integer.cmp(&(whole as i64)) {
            Ordering::Equal => 0.0f64.partial_cmp(&(float - whole)),
            order => Some(order),
        }
    }
    match (a, b) {
        (Value::Float(x), Value::Float(y)) => Some(x.partial_cmp(y)),
        (Value::Float(x), other) => Some(integer_float(integer(other)?, *x).map(Ordering::reverse)),
        (other, Value::Float(y)) => Some(integer_float(integer(other)?, *y)),
        (a, b) => Some(Some(integer(a)?.cmp(&integer(b)?))),
    }
}

/// `a < b`.
pub(crate) fn lt(a: &Value, b: &Value) -> PyResult<bool> {
    if let Some(order) = number_order(a, b) {
        return Ok(order == Some(Ordering::Less));
    }
    match (a, b) {
        (Value::Str(a), Value::Str(b)) => Ok(a < b),
        (Value::List(a), Value::List(b)) => {
            for (x, y) in a.iter().zip(b) {
                if x != y {
                    return lt(x, y);
                }
            }
            Ok(a.len() < b.len())
        }
        _ => Err(PyError::new(
            "TypeError",
            format!(
                "'<' not supported between instances of '{}' and '{}'",
                a.py_type_name(),
                b.py_type_name()
            ),
        )),
    }
}

/// `sorted(items, key=...)` with the comparisons CPython makes, in its order, so that the first pair that
/// cannot be compared is the one Python names. A list of 64 items or more is sorted by the same insertion,
/// which gives the order of any stable sort; the pair a failure names may then be another one.
pub(crate) fn sorted_by<T>(mut items: Vec<T>, mut less: impl FnMut(&T, &T) -> PyResult<bool>) -> PyResult<Vec<T>> {
    let count = items.len();
    if count < 2 {
        return Ok(items);
    }
    // The run the list starts with: descending when the second item is below the first.
    let mut run = 2;
    if less(&items[1], &items[0])? {
        while run < count && less(&items[run], &items[run - 1])? {
            run += 1;
        }
        items[..run].reverse();
    } else {
        while run < count && !less(&items[run], &items[run - 1])? {
            run += 1;
        }
    }
    // Binary insertion of the rest: each item goes behind the items it is not below.
    for start in run..count {
        let (mut left, mut right) = (0, start);
        while left < right {
            let middle = left + ((right - left) >> 1);
            if less(&items[start], &items[middle])? {
                right = middle;
            } else {
                left = middle + 1;
            }
        }
        items[left..=start].rotate_right(1);
    }
    Ok(items)
}

/// `sorted(values)`.
pub(crate) fn sorted(values: Vec<Value>) -> PyResult<Vec<Value>> {
    sorted_by(values, lt)
}

/// `sorted(set(values))`: the values without repetition, in order.
///
/// Python visits a set in the order of its hashes, which shows in one place only: for members that cannot be
/// compared, in which of them the failure names first. Here the members are sorted from the order they were
/// added in.
pub(crate) fn sorted_set(values: impl IntoIterator<Item = Value>) -> PyResult<Vec<Value>> {
    let members: IndexSet<Value> = values.into_iter().collect();
    sorted(members.into_iter().collect())
}

/// The first of the smallest values: `min(values)` of numbers.
pub(crate) fn min_number(values: &[Value]) -> Option<Value> {
    let mut smallest: Option<&Value> = None;
    for value in values {
        match smallest {
            Some(found) if !matches!(number_order(value, found), Some(Some(Ordering::Less))) => {}
            _ => smallest = Some(value),
        }
    }
    smallest.cloned()
}

/// Integer of a rate: a bool counts as 0 or 1.
pub(crate) fn integer(value: &Value) -> i64 {
    match value {
        Value::Bool(flag) => i64::from(*flag),
        Value::Int(integer) => *integer,
        _ => 0,
    }
}

/// `sum(values)` of integers; Python has no bound on an integer, 64 bits are kept here.
pub(crate) fn sum(values: impl IntoIterator<Item = i64>) -> PyResult<i64> {
    values.into_iter().try_fold(0i64, |total, value| {
        total
            .checked_add(value)
            .ok_or_else(|| PyError::new("OverflowError", "sum of rates does not fit in 64 bits"))
    })
}

/// `a / b` of two integers, `b` not zero: the float nearest to the quotient, a tie going to the even one.
pub(crate) fn true_divide(a: i64, b: i64) -> f64 {
    const EXACT: u64 = 1 << 53;
    if a.unsigned_abs() <= EXACT && b.unsigned_abs() <= EXACT {
        return a as f64 / b as f64;
    }
    let negative = (a < 0) != (b < 0);
    let (numerator, denominator) = (u128::from(a.unsigned_abs()), u128::from(b.unsigned_abs()));
    if numerator == 0 {
        return if negative { -0.0 } else { 0.0 };
    }
    // The quotient of the numerator shifted to the top of 128 bits has 65 bits or more.
    let shift = numerator.leading_zeros();
    let (quotient, remainder) = ((numerator << shift) / denominator, (numerator << shift) % denominator);
    let drop = 128 - quotient.leading_zeros() - 53;
    let (mut mantissa, rest) = (quotient >> drop, quotient & ((1u128 << drop) - 1));
    let half = 1u128 << (drop - 1);
    if rest > half || (rest == half && (remainder != 0 || mantissa & 1 == 1)) {
        mantissa += 1;
    }
    let magnitude = mantissa as f64 * 2f64.powi(drop as i32 - shift as i32);
    if negative {
        -magnitude
    } else {
        magnitude
    }
}

/// `repr` of a list of values.
pub(crate) fn list_repr(values: &[Value]) -> String {
    let parts: Vec<String> = values.iter().map(Value::py_repr).collect();
    format!("[{}]", parts.join(", "))
}

/// Number of characters of a string: `len(text)`.
pub(crate) fn text_len(text: &str) -> usize {
    text.chars().count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use awsd_base::{vlist, vmap};

    fn message(result: PyResult<Vec<Value>>) -> String {
        result.unwrap_err().message
    }

    #[test]
    fn sorting_names_the_pair_python_compares_first() {
        let sorted_names = sorted(vec![Value::from("b"), Value::from("a"), Value::from("c")]).unwrap();
        assert_eq!(sorted_names, vec![Value::from("a"), Value::from("b"), Value::from("c")]);
        assert_eq!(
            message(sorted(vec![Value::Int(1), Value::from("a")])),
            "'<' not supported between instances of 'str' and 'int'"
        );
        assert_eq!(
            message(sorted(vec![Value::from("a"), Value::from("b"), Value::Null])),
            "'<' not supported between instances of 'NoneType' and 'str'"
        );
        assert_eq!(
            message(sorted(vec![vmap! {"a" => 1i64}, vmap! {"b" => 1i64}])),
            "'<' not supported between instances of 'dict' and 'dict'"
        );
        assert_eq!(
            sorted(vec![vlist![2i64, "b"], vlist![2i64, "a"], Value::List(vec![])]).unwrap(),
            vec![Value::List(vec![]), vlist![2i64, "a"], vlist![2i64, "b"]]
        );
    }

    #[test]
    fn numbers_compare_across_their_types() {
        assert!(lt(&Value::Bool(false), &Value::Int(1)).unwrap());
        assert!(lt(&Value::Int(1), &Value::Float(1.5)).unwrap());
        assert!(!lt(&Value::Float(f64::NAN), &Value::Int(1)).unwrap());
        assert!(lt(&Value::Int(i64::MAX), &Value::Float(9.3e18)).unwrap());
        assert!(!lt(
            &Value::Int(i64::MAX),
            &Value::Float(9_223_372_036_854_775_807.0 - 1024.0)
        )
        .unwrap());
        assert_eq!(
            min_number(&[Value::Int(5), Value::Bool(true), Value::Int(1)]),
            Some(Value::Bool(true))
        );
    }

    #[test]
    fn integers_divide_to_the_nearest_float() {
        assert_eq!(true_divide(1, 3), 1.0 / 3.0);
        assert_eq!(true_divide(2_000_000_000, 1_000_000_000), 2.0);
        // Python: 9007199254740993 / 3 == 3002399751580331.0, (2**62 + 1) / 3 == 1.5372286728091292e+18.
        assert_eq!(true_divide(9_007_199_254_740_993, 3), 3_002_399_751_580_331.0);
        assert_eq!(true_divide((1 << 62) + 1, 3), 1.537_228_672_809_129_2e18);
        assert_eq!(true_divide(3, (1 << 62) + 1), 6.505_213_034_913_027e-19);
        assert_eq!(true_divide(-i64::MAX, 7), -1.317_624_576_693_539_3e18);
    }

    #[test]
    fn sums_of_rates_stay_within_64_bits() {
        assert_eq!(sum([1, 2, 3]).unwrap(), 6);
        assert_eq!(sum([i64::MAX, 1]).unwrap_err().class, "OverflowError");
    }
}
