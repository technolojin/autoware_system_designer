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

//! The callables of the expression scope: `abs`, `min`, `max`, `round`, `int`, `float`, `str`, and how a call
//! binds its arguments.

use awsd_base::pyfmt::{decimal_digit, is_space};
use indexmap::IndexMap;

use super::ast::CmpOperator;
use super::bigint::BigInt;
use super::mathmodule::{self, MathFunction};
use super::object::{
    as_index, as_ssize_clipped, complex_abs, float_to_int, int_to_float, rich_compare, str_repr, PyValue,
};
use super::parser::MAX_STR_DIGITS;
use super::{PyException, PyResult};

/// Keyword arguments of a call, in the order written.
pub(crate) type Kwargs = IndexMap<String, PyValue>;

/// A function or a type an expression can call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Callable {
    Abs,
    Min,
    Max,
    Round,
    /// The `pow` of the scope: the Python function `_checked_pow` of the parameter resolver.
    CheckedPow,
    Int,
    Float,
    Str,
    Math(MathFunction),
}

impl Callable {
    /// `type(callable).__name__`.
    pub(crate) fn type_name(self) -> &'static str {
        match self {
            Callable::Int | Callable::Float | Callable::Str => "type",
            Callable::CheckedPow => "function",
            _ => "builtin_function_or_method",
        }
    }

    /// `repr(callable)`.
    pub(crate) fn repr(self) -> String {
        match self {
            Callable::Abs => "<built-in function abs>".to_string(),
            Callable::Min => "<built-in function min>".to_string(),
            Callable::Max => "<built-in function max>".to_string(),
            Callable::Round => "<built-in function round>".to_string(),
            // Python writes the address of the function object here, which differs from run to run.
            Callable::CheckedPow => "<function _checked_pow at 0x0>".to_string(),
            Callable::Int => "<class 'int'>".to_string(),
            Callable::Float => "<class 'float'>".to_string(),
            Callable::Str => "<class 'str'>".to_string(),
            Callable::Math(function) => format!("<built-in function {}>", function.name()),
        }
    }
}

/// Names and counts of the parameters of a function that takes keywords, as its argument parser holds them.
pub(crate) struct ArgSpec {
    pub fname: &'static str,
    /// Names of the parameters a keyword can give; the positional-only ones come before them.
    pub keywords: &'static [&'static str],
    pub posonly: usize,
    pub minpos: usize,
    pub maxpos: usize,
}

fn plural(count: usize) -> &'static str {
    if count == 1 {
        ""
    } else {
        "s"
    }
}

/// The arguments of a call by parameter, with the errors of the argument parser of CPython.
pub(crate) fn unpack_keywords(spec: &ArgSpec, args: &[PyValue], kwargs: &Kwargs) -> PyResult<Vec<Option<PyValue>>> {
    let fname = spec.fname;
    let nargs = args.len();
    let mut nkwargs = kwargs.len();
    let maxargs = spec.posonly + spec.keywords.len();
    let minposonly = spec.posonly.min(spec.minpos);
    let mut buf: Vec<Option<PyValue>> = vec![None; maxargs];
    if nkwargs == 0 && spec.minpos <= nargs && nargs <= spec.maxpos {
        for (slot, arg) in buf.iter_mut().zip(args) {
            *slot = Some(arg.clone());
        }
        return Ok(buf);
    }
    if nargs + nkwargs > maxargs {
        return Err(PyException::type_error(format!(
            "{fname}() takes at most {maxargs} {}argument{} ({} given)",
            if nargs == 0 { "keyword " } else { "" },
            plural(maxargs),
            nargs + nkwargs
        )));
    }
    if nargs > spec.maxpos {
        if spec.maxpos == 0 {
            return Err(PyException::type_error(format!(
                "{fname}() takes no positional arguments"
            )));
        }
        return Err(PyException::type_error(format!(
            "{fname}() takes {} {} positional argument{} ({nargs} given)",
            if spec.minpos == spec.maxpos {
                "exactly"
            } else {
                "at most"
            },
            spec.maxpos,
            plural(spec.maxpos)
        )));
    }
    if nargs < minposonly {
        return Err(PyException::type_error(format!(
            "{fname}() takes {} {minposonly} positional argument{} ({nargs} given)",
            if minposonly < spec.maxpos {
                "at least"
            } else {
                "exactly"
            },
            plural(minposonly)
        )));
    }
    for (slot, arg) in buf.iter_mut().zip(args) {
        *slot = Some(arg.clone());
    }
    let reqlimit = spec.minpos;
    let first_by_name = nargs.max(spec.posonly);
    for (index, slot) in buf.iter_mut().enumerate().take(maxargs).skip(first_by_name) {
        let keyword = spec.keywords[index - spec.posonly];
        let current = if nkwargs > 0 {
            kwargs.get(keyword)
        } else if index >= reqlimit {
            break;
        } else {
            None
        };
        match current {
            Some(value) => {
                *slot = Some(value.clone());
                nkwargs -= 1;
            }
            None if index < spec.minpos => {
                return Err(PyException::type_error(format!(
                    "{fname}() missing required argument '{keyword}' (pos {})",
                    index + 1
                )));
            }
            None => {}
        }
    }
    if nkwargs > 0 {
        for index in spec.posonly..nargs {
            let keyword = spec.keywords[index - spec.posonly];
            if kwargs.contains_key(keyword) {
                return Err(PyException::type_error(format!(
                    "argument for {fname}() given by name ('{keyword}') and position ({})",
                    index + 1
                )));
            }
        }
        for key in kwargs.keys() {
            if !spec.keywords.contains(&key.as_str()) {
                return Err(PyException::type_error(format!(
                    "'{key}' is an invalid keyword argument for {fname}()"
                )));
            }
        }
    }
    Ok(buf)
}

/// The error of a function that takes no keyword argument, when it is given one.
pub(crate) fn no_keywords(name: &str, kwargs: &Kwargs) -> PyResult<()> {
    if kwargs.is_empty() {
        Ok(())
    } else {
        Err(PyException::type_error(format!("{name}() takes no keyword arguments")))
    }
}

/// The one argument of a function that takes exactly one.
pub(crate) fn one_argument<'a>(name: &str, args: &'a [PyValue], kwargs: &Kwargs) -> PyResult<&'a PyValue> {
    no_keywords(name, kwargs)?;
    match args {
        [arg] => Ok(arg),
        _ => Err(PyException::type_error(format!(
            "{name}() takes exactly one argument ({} given)",
            args.len()
        ))),
    }
}

/// The check of the number of positional arguments of a function that takes a range of them.
pub(crate) fn check_positional(name: &str, nargs: usize, min: usize, max: usize) -> PyResult<()> {
    if nargs < min {
        return Err(PyException::type_error(format!(
            "{name} expected {}{min} argument{}, got {nargs}",
            if min == max { "" } else { "at least " },
            plural(min)
        )));
    }
    if nargs > max {
        return Err(PyException::type_error(format!(
            "{name} expected {}{max} argument{}, got {nargs}",
            if min == max { "" } else { "at most " },
            plural(max)
        )));
    }
    Ok(())
}

/// `func(*args, **kwargs)`.
pub(crate) fn call(func: &PyValue, args: &[PyValue], kwargs: &Kwargs) -> PyResult<PyValue> {
    let PyValue::Function(callable) = func else {
        return Err(PyException::type_error(format!(
            "'{}' object is not callable",
            func.type_name()
        )));
    };
    match callable {
        Callable::Abs => builtin_abs(one_argument("abs", args, kwargs)?),
        Callable::Min => min_max(args, kwargs, CmpOperator::Lt),
        Callable::Max => min_max(args, kwargs, CmpOperator::Gt),
        Callable::Round => builtin_round(args, kwargs),
        Callable::CheckedPow => crate::builder::parameters::parameter_resolver::call_checked_pow(args, kwargs),
        Callable::Int => int_new(args, kwargs),
        Callable::Float => float_new(args, kwargs),
        Callable::Str => str_new(args, kwargs),
        Callable::Math(function) => mathmodule::call(*function, args, kwargs),
    }
}

fn builtin_abs(value: &PyValue) -> PyResult<PyValue> {
    match value {
        PyValue::Bool(x) => Ok(PyValue::int(*x as i64)),
        PyValue::Int(x) => Ok(PyValue::Int(x.abs())),
        PyValue::Float(x) => Ok(PyValue::float(x.abs())),
        PyValue::Complex(real, imag) => Ok(PyValue::float(complex_abs(*real, *imag)?)),
        other => Err(PyException::type_error(format!(
            "bad operand type for abs(): '{}'",
            other.type_name()
        ))),
    }
}

fn min_max(args: &[PyValue], kwargs: &Kwargs, op: CmpOperator) -> PyResult<PyValue> {
    let name = if op == CmpOperator::Lt { "min" } else { "max" };
    if args.is_empty() {
        return Err(PyException::type_error(format!(
            "{name} expected at least 1 argument, got 0"
        )));
    }
    if kwargs.len() > 2 {
        return Err(PyException::type_error(format!(
            "{name}() takes at most 2 keyword arguments ({} given)",
            kwargs.len()
        )));
    }
    if let Some(key) = kwargs.keys().find(|key| !matches!(key.as_str(), "key" | "default")) {
        return Err(PyException::type_error(format!(
            "'{key}' is an invalid keyword argument for {name}()"
        )));
    }
    let keyfunc = kwargs.get("key").filter(|key| !matches!(key, PyValue::None));
    let default = kwargs.get("default");
    let items = if args.len() > 1 {
        if default.is_some() {
            return Err(PyException::type_error(format!(
                "Cannot specify a default for {name}() with multiple positional arguments"
            )));
        }
        args.to_vec()
    } else {
        args[0].iterate()?
    };
    let mut best: Option<(PyValue, PyValue)> = None;
    for item in items {
        let value = match keyfunc {
            Some(keyfunc) => call(keyfunc, std::slice::from_ref(&item), &Kwargs::new())?,
            None => item.clone(),
        };
        match &best {
            None => best = Some((item, value)),
            Some((_, best_value)) => {
                if rich_compare(op, &value, best_value)? {
                    best = Some((item, value));
                }
            }
        }
    }
    match (best, default) {
        (Some((item, _)), _) => Ok(item),
        (None, Some(default)) => Ok(default.clone()),
        (None, None) => Err(PyException::value_error(format!("{name}() iterable argument is empty"))),
    }
}

const ROUND_SPEC: ArgSpec = ArgSpec {
    fname: "round",
    keywords: &["number", "ndigits"],
    posonly: 0,
    minpos: 1,
    maxpos: 2,
};

/// Largest number of decimals at which rounding changes a float, and the smallest at which it leaves a
/// digit.
const NDIGITS_MAX: i64 = 323;
const NDIGITS_MIN: i64 = -308;

fn ten_pow(exponent: u64) -> BigInt {
    BigInt::from_u64(10).pow(exponent)
}

/// A quotient rounded to the nearest integer, a tie to the even one; `denominator` is positive.
fn div_round_half_even(numerator: &BigInt, denominator: &BigInt) -> BigInt {
    let Some((quotient, remainder)) = numerator.divmod(denominator) else {
        return BigInt::zero();
    };
    let twice = remainder.add(&remainder);
    match twice.cmp(denominator) {
        std::cmp::Ordering::Greater => quotient.add(&BigInt::from_i64(1)),
        std::cmp::Ordering::Equal if quotient.is_odd() => quotient.add(&BigInt::from_i64(1)),
        _ => quotient,
    }
}

/// A finite float rounded to `ndigits` decimals: the decimal value nearest to the exact value of the float,
/// a tie to the even digit, read back as a float.
fn double_round(x: f64, ndigits: i64) -> PyResult<f64> {
    let bits = x.to_bits();
    let biased = ((bits >> 52) & 0x7ff) as i64;
    let fraction = bits & ((1u64 << 52) - 1);
    let (mantissa, exponent) = if biased == 0 {
        (fraction, -1074)
    } else {
        (fraction | (1u64 << 52), biased - 1075)
    };
    if mantissa == 0 {
        return Ok(x);
    }
    let magnitude = BigInt::from_u64(mantissa);
    let two = BigInt::from_u64(2);
    let text = if ndigits >= 0 {
        if exponent >= 0 {
            // An integer has no decimals to round.
            return Ok(x);
        }
        let scaled = magnitude.mul(&ten_pow(ndigits as u64));
        let rounded = div_round_half_even(&scaled, &two.pow((-exponent) as u64));
        format!("{}e-{ndigits}", rounded.to_decimal_string())
    } else {
        let unit = ten_pow((-ndigits) as u64);
        let rounded = if exponent >= 0 {
            div_round_half_even(&magnitude.mul(&two.pow(exponent as u64)), &unit)
        } else {
            div_round_half_even(&magnitude, &unit.mul(&two.pow((-exponent) as u64)))
        };
        format!("{}e{}", rounded.to_decimal_string(), -ndigits)
    };
    let rounded: f64 = text.parse().unwrap_or(f64::NAN);
    if rounded.is_infinite() {
        return Err(PyException::overflow_error("rounded value too large to represent"));
    }
    Ok(if x.is_sign_negative() { -rounded } else { rounded })
}

fn builtin_round(args: &[PyValue], kwargs: &Kwargs) -> PyResult<PyValue> {
    let mut bound = unpack_keywords(&ROUND_SPEC, args, kwargs)?.into_iter();
    let number = bound.next().flatten().unwrap_or(PyValue::None);
    let ndigits = bound.next().flatten().filter(|value| !matches!(value, PyValue::None));
    match &number {
        PyValue::Float(x) => {
            let x = *x;
            let Some(ndigits) = ndigits else {
                let mut rounded = x.round();
                if (x - rounded).abs() == 0.5 {
                    rounded = 2.0 * (x / 2.0).round();
                }
                return Ok(PyValue::Int(float_to_int(rounded)?));
            };
            let ndigits = as_ssize_clipped(&ndigits)?;
            if !x.is_finite() {
                return Ok(PyValue::float(x));
            }
            if ndigits > NDIGITS_MAX {
                Ok(PyValue::float(x))
            } else if ndigits < NDIGITS_MIN {
                Ok(PyValue::float(0.0 * x))
            } else {
                Ok(PyValue::float(double_round(x, ndigits)?))
            }
        }
        PyValue::Int(_) | PyValue::Bool(_) => {
            let value = as_index(&number)?;
            let Some(ndigits) = ndigits else {
                return Ok(PyValue::Int(value));
            };
            let ndigits = as_index(&ndigits)?;
            if !ndigits.is_negative() {
                return Ok(PyValue::Int(value));
            }
            // A power of ten beyond four times the value rounds it to zero; Python computes the power
            // whatever its size.
            let places = match ndigits.neg().to_i64() {
                Some(places) if (places as u64).saturating_mul(3) <= value.bit_length() + 2 => places as u64,
                _ => return Ok(PyValue::Int(BigInt::zero())),
            };
            let unit = ten_pow(places);
            let Some((quotient, mut remainder)) = value.divmod(&unit) else {
                return Ok(PyValue::Int(value));
            };
            let twice = remainder.add(&remainder);
            let order = twice.cmp(&unit);
            if order == std::cmp::Ordering::Greater || (order == std::cmp::Ordering::Equal && quotient.is_odd()) {
                remainder = remainder.sub(&unit);
            }
            Ok(PyValue::Int(value.sub(&remainder)))
        }
        other => Err(PyException::type_error(format!(
            "type {} doesn't define __round__ method",
            other.type_name()
        ))),
    }
}

const INT_SPEC: ArgSpec = ArgSpec {
    fname: "int",
    keywords: &["base"],
    posonly: 1,
    minpos: 0,
    maxpos: 2,
};

/// The text of a number as `int` and `float` read it: white space of any script as a space, digits of any
/// script as ASCII digits, and the text cut after the first character that is neither.
fn transform_decimal_and_space_to_ascii(text: &str) -> Vec<u8> {
    if text.is_ascii() {
        return text.as_bytes().to_vec();
    }
    let mut out = Vec::with_capacity(text.len());
    for c in text.chars() {
        if (c as u32) < 127 {
            out.push(c as u8);
        } else if is_space(c) {
            out.push(b' ');
        } else if let Some(digit) = decimal_digit(c) {
            out.push(b'0' + digit as u8);
        } else {
            out.push(b'?');
            break;
        }
    }
    out
}

fn is_c_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

fn digit_value(byte: u8) -> u32 {
    (byte as char).to_digit(36).unwrap_or(37)
}

/// `repr(text)` cut to the 200 characters an error message of `int` shows.
fn repr_200(text: &str) -> String {
    str_repr(text).chars().take(200).collect()
}

/// `int(text, base)`; `base` is 0 or from 2 to 36.
fn int_from_text(text: &str, base: u32) -> PyResult<BigInt> {
    let invalid = || {
        PyException::value_error(format!(
            "invalid literal for int() with base {base}: {}",
            repr_200(text)
        ))
    };
    let buffer = transform_decimal_and_space_to_ascii(text);
    // The reader works on a C string: it ends at the first null character.
    let terminated = buffer.iter().position(|byte| *byte == 0);
    let s = &buffer[..terminated.unwrap_or(buffer.len())];
    let at = |index: usize| s.get(index).copied().unwrap_or(0);
    let mut pos = 0;
    while is_c_space(at(pos)) {
        pos += 1;
    }
    let mut negative = false;
    if at(pos) == b'+' {
        pos += 1;
    } else if at(pos) == b'-' {
        pos += 1;
        negative = true;
    }
    let mut radix = base;
    let mut error_if_nonzero = false;
    if radix == 0 {
        if at(pos) != b'0' {
            radix = 10;
        } else {
            radix = match at(pos + 1) {
                b'x' | b'X' => 16,
                b'o' | b'O' => 8,
                b'b' | b'B' => 2,
                _ => {
                    error_if_nonzero = true;
                    10
                }
            };
        }
    }
    if at(pos) == b'0'
        && matches!(
            (radix, at(pos + 1)),
            (16, b'x' | b'X') | (8, b'o' | b'O') | (2, b'b' | b'B')
        )
    {
        pos += 2;
        if at(pos) == b'_' {
            pos += 1;
        }
    }
    let start = pos;
    if at(start) == b'_' {
        return Err(invalid());
    }
    let mut digits = Vec::new();
    let mut prev = 0u8;
    while digit_value(at(pos)) < radix || at(pos) == b'_' {
        if at(pos) == b'_' {
            if prev == b'_' {
                return Err(invalid());
            }
        } else {
            digits.push(at(pos));
        }
        prev = at(pos);
        pos += 1;
    }
    if prev == b'_' || pos == start {
        return Err(invalid());
    }
    while is_c_space(at(pos)) {
        pos += 1;
    }
    if pos != s.len() {
        return Err(invalid());
    }
    if !radix.is_power_of_two() && digits.len() > MAX_STR_DIGITS {
        return Err(PyException::value_error(format!(
            "Exceeds the limit ({MAX_STR_DIGITS} digits) for integer string conversion: value has {} digits; use \
             sys.set_int_max_str_digits() to increase the limit",
            digits.len()
        )));
    }
    let value = BigInt::parse_radix(&digits, radix).ok_or_else(invalid)?;
    if (error_if_nonzero && !value.is_zero()) || terminated.is_some() {
        return Err(invalid());
    }
    Ok(if negative { value.neg() } else { value })
}

fn int_new(args: &[PyValue], kwargs: &Kwargs) -> PyResult<PyValue> {
    let mut bound = unpack_keywords(&INT_SPEC, args, kwargs)?.into_iter();
    let x = bound.next().flatten();
    let base = bound.next().flatten();
    let Some(x) = x else {
        if base.is_some() {
            return Err(PyException::type_error("int() missing string argument"));
        }
        return Ok(PyValue::int(0));
    };
    let Some(base) = base else {
        return match &x {
            PyValue::Int(_) => Ok(x.clone()),
            PyValue::Bool(value) => Ok(PyValue::int(*value as i64)),
            PyValue::Float(value) => Ok(PyValue::Int(float_to_int(*value)?)),
            PyValue::Str(text) => Ok(PyValue::Int(int_from_text(text, 10)?)),
            other => Err(PyException::type_error(format!(
                "int() argument must be a string, a bytes-like object or a real number, not '{}'",
                other.type_name()
            ))),
        };
    };
    let base = as_ssize_clipped(&base)?;
    if (base != 0 && base < 2) || base > 36 {
        return Err(PyException::value_error("int() base must be >= 2 and <= 36, or 0"));
    }
    match &x {
        PyValue::Str(text) => Ok(PyValue::Int(int_from_text(text, base as u32)?)),
        _ => Err(PyException::type_error(
            "int() can't convert non-string with explicit base",
        )),
    }
}

/// Length of the number at the start of `s`, in the grammar of the C library reader of Python: digits with
/// an optional point and an optional exponent; 0 when there is none.
fn decimal_number_len(s: &[u8]) -> usize {
    let at = |index: usize| s.get(index).copied().unwrap_or(0);
    let mut pos = 0;
    if matches!(at(pos), b'+' | b'-') {
        pos += 1;
    }
    let mut digits = 0;
    while at(pos).is_ascii_digit() {
        pos += 1;
        digits += 1;
    }
    if at(pos) == b'.' {
        pos += 1;
        while at(pos).is_ascii_digit() {
            pos += 1;
            digits += 1;
        }
    }
    if digits == 0 {
        return 0;
    }
    if matches!(at(pos), b'e' | b'E') {
        let mut end = pos + 1;
        if matches!(at(end), b'+' | b'-') {
            end += 1;
        }
        if at(end).is_ascii_digit() {
            while at(end).is_ascii_digit() {
                end += 1;
            }
            pos = end;
        }
    }
    pos
}

/// `float(text)`.
pub(crate) fn float_from_text(text: &str) -> PyResult<f64> {
    let invalid = || PyException::value_error(format!("could not convert string to float: {}", str_repr(text)));
    let buffer = transform_decimal_and_space_to_ascii(text);
    let mut s: &[u8] = &buffer;
    while let [first, rest @ ..] = s {
        if !is_c_space(*first) {
            break;
        }
        s = rest;
    }
    if s.is_empty() {
        return Err(invalid());
    }
    while s.len() > 1 && is_c_space(s[s.len() - 1]) {
        s = &s[..s.len() - 1];
    }
    // An underscore stands between two digits.
    let mut cleaned = Vec::with_capacity(s.len());
    let mut prev = 0u8;
    for byte in s {
        if *byte == 0 {
            return Err(invalid());
        }
        if *byte == b'_' {
            if !prev.is_ascii_digit() {
                return Err(invalid());
            }
        } else {
            cleaned.push(*byte);
            if prev == b'_' && !byte.is_ascii_digit() {
                return Err(invalid());
            }
        }
        prev = *byte;
    }
    if prev == b'_' {
        return Err(invalid());
    }
    let length = decimal_number_len(&cleaned);
    if length == 0 {
        // No number: an infinity or a NaN, in any case.
        let lowered = String::from_utf8_lossy(&cleaned).to_ascii_lowercase();
        let (negative, body) = match lowered.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, lowered.strip_prefix('+').unwrap_or(&lowered)),
        };
        let value = match body {
            "inf" | "infinity" => f64::INFINITY,
            "nan" => f64::NAN,
            _ => return Err(invalid()),
        };
        return Ok(if negative { -value } else { value });
    }
    if length != cleaned.len() {
        return Err(invalid());
    }
    std::str::from_utf8(&cleaned)
        .ok()
        .and_then(|number| number.parse::<f64>().ok())
        .ok_or_else(invalid)
}

fn float_new(args: &[PyValue], kwargs: &Kwargs) -> PyResult<PyValue> {
    no_keywords("float", kwargs)?;
    check_positional("float", args.len(), 0, 1)?;
    let Some(x) = args.first() else {
        return Ok(PyValue::float(0.0));
    };
    match x {
        PyValue::Float(_) => Ok(x.clone()),
        PyValue::Str(text) => Ok(PyValue::float(float_from_text(text)?)),
        PyValue::Bool(value) => Ok(PyValue::float(f64::from(u8::from(*value)))),
        PyValue::Int(value) => Ok(PyValue::float(int_to_float(value)?)),
        other => Err(PyException::type_error(format!(
            "float() argument must be a string or a real number, not '{}'",
            other.type_name()
        ))),
    }
}

const STR_SPEC: ArgSpec = ArgSpec {
    fname: "str",
    keywords: &["object", "encoding", "errors"],
    posonly: 0,
    minpos: 0,
    maxpos: 3,
};

fn str_new(args: &[PyValue], kwargs: &Kwargs) -> PyResult<PyValue> {
    let bound = unpack_keywords(&STR_SPEC, args, kwargs)?;
    let mut decoding = false;
    for (index, name) in [(1, "encoding"), (2, "errors")] {
        match &bound[index] {
            None => {}
            Some(PyValue::Str(text)) => {
                if text.contains('\0') {
                    return Err(PyException::value_error("embedded null character"));
                }
                decoding = true;
            }
            Some(other) => {
                return Err(PyException::type_error(format!(
                    "str() argument '{name}' must be str, not {}",
                    if matches!(other, PyValue::None) {
                        "None"
                    } else {
                        other.type_name()
                    }
                )));
            }
        }
    }
    let Some(object) = &bound[0] else {
        return Ok(PyValue::str(""));
    };
    if !decoding {
        return match object {
            PyValue::Str(_) => Ok(object.clone()),
            other => Ok(PyValue::str(other.repr()?)),
        };
    }
    match object {
        PyValue::Str(_) => Err(PyException::type_error("decoding str is not supported")),
        other => Err(PyException::type_error(format!(
            "decoding to str: need a bytes-like object, {} found",
            other.type_name()
        ))),
    }
}
