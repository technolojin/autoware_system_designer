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

//! Values of a Python expression and the operators of the interpreter on them.
//!
//! Each operator follows the CPython 3.12 implementation of the types involved: which type answers, the
//! value it gives and the exception it raises.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::sync::Arc;

use awsd_base::pyfmt::float_repr;

use super::ast::{BinOperator, CmpOperator};
use super::bigint::{BigInt, DivError};
use super::builtins::Callable;
use super::parser::MAX_STR_DIGITS;
use super::unicode::is_printable;
use super::{PyException, PyResult};

/// Bits of the float that is the `math.nan` object: a NaN that is equal to nothing and identical to itself.
const MATH_NAN_BITS: u64 = 0x7ff8_0000_0000_0001;

/// A value an expression has.
#[derive(Clone, Debug)]
pub enum PyValue {
    None,
    Bool(bool),
    Int(BigInt),
    /// Built with [`PyValue::float`], except for the `math.nan` object.
    Float(f64),
    Complex(f64, f64),
    Str(Arc<str>),
    List(Arc<Vec<PyValue>>),
    Tuple(Arc<Vec<PyValue>>),
    /// A function or a type of the scope.
    Function(Callable),
    /// The module `math`.
    Module,
}

/// A number as arithmetic sees it: a bool is an int.
enum Num<'a> {
    Int(Cow<'a, BigInt>),
    Float(f64),
    Complex(f64, f64),
}

impl PyValue {
    /// A new float object.
    pub(crate) fn float(x: f64) -> PyValue {
        if x.is_nan() {
            // Any NaN but the one of `math.nan`, with its sign.
            PyValue::Float(f64::from_bits((x.to_bits() & (1 << 63)) | 0x7ff8_0000_0000_0000))
        } else {
            PyValue::Float(x)
        }
    }

    /// The object `math.nan`.
    pub(crate) fn math_nan() -> PyValue {
        PyValue::Float(f64::from_bits(MATH_NAN_BITS))
    }

    /// An `int` of a machine word.
    pub(crate) fn int(value: i64) -> PyValue {
        PyValue::Int(BigInt::from_i64(value))
    }

    /// A `str`.
    pub(crate) fn str(text: impl AsRef<str>) -> PyValue {
        PyValue::Str(Arc::from(text.as_ref()))
    }

    /// A `list` of the items.
    pub(crate) fn list(items: Vec<PyValue>) -> PyValue {
        PyValue::List(Arc::new(items))
    }

    /// A `tuple` of the items.
    pub(crate) fn tuple(items: Vec<PyValue>) -> PyValue {
        PyValue::Tuple(Arc::new(items))
    }

    /// `type(value).__name__`.
    pub fn type_name(&self) -> &'static str {
        match self {
            PyValue::None => "NoneType",
            PyValue::Bool(_) => "bool",
            PyValue::Int(_) => "int",
            PyValue::Float(_) => "float",
            PyValue::Complex(..) => "complex",
            PyValue::Str(_) => "str",
            PyValue::List(_) => "list",
            PyValue::Tuple(_) => "tuple",
            PyValue::Function(callable) => callable.type_name(),
            PyValue::Module => "module",
        }
    }

    /// `bool(value)`.
    pub(crate) fn truthy(&self) -> bool {
        match self {
            PyValue::None => false,
            PyValue::Bool(value) => *value,
            PyValue::Int(value) => !value.is_zero(),
            PyValue::Float(value) => *value != 0.0,
            PyValue::Complex(real, imag) => *real != 0.0 || *imag != 0.0,
            PyValue::Str(text) => !text.is_empty(),
            PyValue::List(items) | PyValue::Tuple(items) => !items.is_empty(),
            PyValue::Function(_) | PyValue::Module => true,
        }
    }

    /// `repr(value)`; an int beyond the digits Python converts to text is an error.
    pub fn repr(&self) -> PyResult<String> {
        Ok(match self {
            PyValue::None => "None".to_string(),
            PyValue::Bool(true) => "True".to_string(),
            PyValue::Bool(false) => "False".to_string(),
            PyValue::Int(value) => int_to_str(value)?,
            PyValue::Float(value) => float_repr(*value),
            PyValue::Complex(real, imag) => complex_repr(*real, *imag),
            PyValue::Str(text) => str_repr(text),
            PyValue::List(items) => format!("[{}]", repr_items(items)?),
            PyValue::Tuple(items) if items.len() == 1 => format!("({},)", repr_items(items)?),
            PyValue::Tuple(items) => format!("({})", repr_items(items)?),
            PyValue::Function(callable) => callable.repr(),
            PyValue::Module => "<module 'math' (built-in)>".to_string(),
        })
    }

    /// `str(value)`.
    pub fn to_str(&self) -> PyResult<String> {
        match self {
            PyValue::Str(text) => Ok(text.to_string()),
            _ => self.repr(),
        }
    }

    /// `a is b`, for the objects whose identity an operator can tell from their value.
    fn identical(&self, other: &PyValue) -> bool {
        match (self, other) {
            (PyValue::Float(a), PyValue::Float(b)) => a.to_bits() == MATH_NAN_BITS && b.to_bits() == MATH_NAN_BITS,
            (PyValue::List(a), PyValue::List(b)) | (PyValue::Tuple(a), PyValue::Tuple(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    fn num(&self) -> Option<Num<'_>> {
        match self {
            PyValue::Bool(value) => Some(Num::Int(Cow::Owned(BigInt::from_i64(*value as i64)))),
            PyValue::Int(value) => Some(Num::Int(Cow::Borrowed(value))),
            PyValue::Float(value) => Some(Num::Float(*value)),
            PyValue::Complex(real, imag) => Some(Num::Complex(*real, *imag)),
            _ => None,
        }
    }

    /// The int of an int or a bool.
    pub(crate) fn as_int(&self) -> Option<Cow<'_, BigInt>> {
        match self {
            PyValue::Bool(value) => Some(Cow::Owned(BigInt::from_i64(*value as i64))),
            PyValue::Int(value) => Some(Cow::Borrowed(value)),
            _ => None,
        }
    }

    /// Number of items of a str, a list or a tuple.
    pub(crate) fn sequence_len(&self) -> Option<usize> {
        match self {
            PyValue::Str(text) => Some(text.chars().count()),
            PyValue::List(items) | PyValue::Tuple(items) => Some(items.len()),
            _ => None,
        }
    }

    /// The items `iter(value)` gives.
    pub(crate) fn iterate(&self) -> PyResult<Vec<PyValue>> {
        match self {
            PyValue::Str(text) => Ok(text.chars().map(|c| PyValue::str(c.to_string())).collect()),
            PyValue::List(items) | PyValue::Tuple(items) => Ok(items.as_ref().clone()),
            other => Err(PyException::type_error(format!(
                "'{}' object is not iterable",
                other.type_name()
            ))),
        }
    }
}

fn repr_items(items: &[PyValue]) -> PyResult<String> {
    let mut parts = Vec::with_capacity(items.len());
    for item in items {
        parts.push(item.repr()?);
    }
    Ok(parts.join(", "))
}

/// `str(value)` of an int.
pub(crate) fn int_to_str(value: &BigInt) -> PyResult<String> {
    // 10 ** 4300 has 14285 bits: an int of more bits has more digits than Python converts.
    let text = if value.bit_length() > 14300 {
        None
    } else {
        Some(value.to_decimal_string())
    };
    match text {
        Some(text) if text.len() - usize::from(value.is_negative()) <= MAX_STR_DIGITS => Ok(text),
        _ => Err(PyException::value_error(format!(
            "Exceeds the limit ({MAX_STR_DIGITS} digits) for integer string conversion; use \
             sys.set_int_max_str_digits() to increase the limit"
        ))),
    }
}

/// A part of a complex number as its `repr` writes it.
fn complex_part(x: f64, signed: bool) -> String {
    let text = float_repr(x);
    let text = text.strip_suffix(".0").unwrap_or(&text);
    if signed && !text.starts_with('-') {
        format!("+{text}")
    } else {
        text.to_string()
    }
}

fn complex_repr(real: f64, imag: f64) -> String {
    if real == 0.0 && real.is_sign_positive() {
        format!("{}j", complex_part(imag, false))
    } else {
        format!("({}{}j)", complex_part(real, false), complex_part(imag, true))
    }
}

/// `repr(text)` of a str.
pub(crate) fn str_repr(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(text.len() + 2);
    out.push(quote);
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if !is_printable(c) => {
                let code = c as u32;
                if code < 0x100 {
                    out.push_str(&format!("\\x{code:02x}"));
                } else if code < 0x10000 {
                    out.push_str(&format!("\\u{code:04x}"));
                } else {
                    out.push_str(&format!("\\U{code:08x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// `repr(value)` of a bytes object.
pub(crate) fn bytes_repr(bytes: &[u8]) -> String {
    let quote = if bytes.contains(&b'\'') && !bytes.contains(&b'"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(bytes.len() + 3);
    out.push('b');
    out.push(quote);
    for byte in bytes {
        match *byte {
            b'\\' => out.push_str("\\\\"),
            b'\t' => out.push_str("\\t"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            byte if byte as char == quote => {
                out.push('\\');
                out.push(quote);
            }
            byte if !(b' '..0x7f).contains(&byte) => out.push_str(&format!("\\x{byte:02x}")),
            byte => out.push(byte as char),
        }
    }
    out.push(quote);
    out
}

// -------------------------------------------------------------------------------------------------------------
// Conversions between numbers

/// `float(value)` of an int.
pub(crate) fn int_to_float(value: &BigInt) -> PyResult<f64> {
    value
        .to_f64()
        .ok_or_else(|| PyException::overflow_error("int too large to convert to float"))
}

/// `int(value)` of a float: toward zero.
pub(crate) fn float_to_int(value: f64) -> PyResult<BigInt> {
    if value.is_nan() {
        return Err(PyException::value_error("cannot convert float NaN to integer"));
    }
    BigInt::from_f64(value).ok_or_else(|| PyException::overflow_error("cannot convert float infinity to integer"))
}

/// The C double of a real number, as `PyFloat_AsDouble` gives it.
pub(crate) fn as_double(value: &PyValue) -> PyResult<f64> {
    match value {
        PyValue::Float(x) => Ok(*x),
        PyValue::Bool(x) => Ok(f64::from(u8::from(*x))),
        PyValue::Int(x) => int_to_float(x),
        other => Err(PyException::type_error(format!(
            "must be real number, not {}",
            other.type_name()
        ))),
    }
}

/// The int of a value that is an index: `operator.index(value)`.
pub(crate) fn as_index(value: &PyValue) -> PyResult<BigInt> {
    match value.as_int() {
        Some(int) => Ok(int.into_owned()),
        None => Err(PyException::type_error(format!(
            "'{}' object cannot be interpreted as an integer",
            value.type_name()
        ))),
    }
}

/// An index as a C `Py_ssize_t`, at its bounds when the int is beyond them.
pub(crate) fn as_ssize_clipped(value: &PyValue) -> PyResult<i64> {
    let index = as_index(value)?;
    Ok(index
        .to_i64()
        .unwrap_or(if index.is_negative() { i64::MIN } else { i64::MAX }))
}

fn to_double(value: &Num) -> PyResult<f64> {
    match value {
        Num::Int(x) => int_to_float(x),
        Num::Float(x) => Ok(*x),
        Num::Complex(real, _) => Ok(*real),
    }
}

fn to_complex(value: &Num) -> PyResult<(f64, f64)> {
    match value {
        Num::Complex(real, imag) => Ok((*real, *imag)),
        other => Ok((to_double(other)?, 0.0)),
    }
}

// -------------------------------------------------------------------------------------------------------------
// Arithmetic

fn operator_symbol(op: BinOperator) -> &'static str {
    match op {
        BinOperator::Add => "+",
        BinOperator::Sub => "-",
        BinOperator::Mult => "*",
        BinOperator::MatMult => "@",
        BinOperator::Div => "/",
        BinOperator::Mod => "%",
        BinOperator::Pow => "** or pow()",
        BinOperator::LShift => "<<",
        BinOperator::RShift => ">>",
        BinOperator::BitOr => "|",
        BinOperator::BitXor => "^",
        BinOperator::BitAnd => "&",
        BinOperator::FloorDiv => "//",
    }
}

fn unsupported(op: BinOperator, left: &PyValue, right: &PyValue) -> PyException {
    PyException::type_error(format!(
        "unsupported operand type(s) for {}: '{}' and '{}'",
        operator_symbol(op),
        left.type_name(),
        right.type_name()
    ))
}

/// True when `x` is an odd integer.
fn is_odd_integer(x: f64) -> bool {
    (x.abs() % 2.0) == 1.0
}

fn int_arithmetic(op: BinOperator, a: &BigInt, b: &BigInt) -> PyResult<PyValue> {
    Ok(match op {
        BinOperator::Add => PyValue::Int(a.add(b)),
        BinOperator::Sub => PyValue::Int(a.sub(b)),
        BinOperator::Mult => PyValue::Int(a.mul(b)),
        BinOperator::Div => match a.true_divide(b) {
            Ok(value) => PyValue::float(value),
            Err(DivError::ZeroDivision) => return Err(PyException::zero_division("division by zero")),
            Err(DivError::Overflow) => {
                return Err(PyException::overflow_error(
                    "integer division result too large for a float",
                ))
            }
        },
        BinOperator::FloorDiv => match a.divmod(b) {
            Some((quotient, _)) => PyValue::Int(quotient),
            None => return Err(PyException::zero_division("integer division or modulo by zero")),
        },
        BinOperator::Mod => match a.divmod(b) {
            Some((_, remainder)) => PyValue::Int(remainder),
            None => return Err(PyException::zero_division("integer modulo by zero")),
        },
        BinOperator::Pow => {
            if b.is_negative() {
                return float_pow(int_to_float(a)?, int_to_float(b)?);
            }
            match b.to_i64() {
                Some(exponent) => PyValue::Int(a.pow(exponent as u64)),
                // Only 0, 1 and -1 have a power this far.
                None if a.is_zero() => PyValue::Int(BigInt::zero()),
                None if a.abs() == BigInt::from_i64(1) => {
                    PyValue::int(if a.is_negative() && b.is_odd() { -1 } else { 1 })
                }
                None => return Err(PyException::new("MemoryError", "")),
            }
        }
        _ => return Err(PyException::type_error("unsupported operator")),
    })
}

fn float_arithmetic(op: BinOperator, a: f64, b: f64) -> PyResult<PyValue> {
    Ok(PyValue::float(match op {
        BinOperator::Add => a + b,
        BinOperator::Sub => a - b,
        BinOperator::Mult => a * b,
        BinOperator::Div => {
            if b == 0.0 {
                return Err(PyException::zero_division("float division by zero"));
            }
            a / b
        }
        BinOperator::FloorDiv => {
            if b == 0.0 {
                return Err(PyException::zero_division("float floor division by zero"));
            }
            let mut modulo = a % b;
            let mut div = (a - modulo) / b;
            if modulo != 0.0 {
                if (b < 0.0) != (modulo < 0.0) {
                    modulo += b;
                    div -= 1.0;
                }
            } else {
                modulo = 0.0f64.copysign(b);
            }
            let _ = modulo;
            if div != 0.0 {
                let mut floordiv = div.floor();
                if div - floordiv > 0.5 {
                    floordiv += 1.0;
                }
                floordiv
            } else {
                0.0f64.copysign(a / b)
            }
        }
        BinOperator::Mod => {
            if b == 0.0 {
                return Err(PyException::zero_division("float modulo"));
            }
            let mut modulo = a % b;
            if modulo != 0.0 {
                if (b < 0.0) != (modulo < 0.0) {
                    modulo += b;
                }
            } else {
                modulo = 0.0f64.copysign(b);
            }
            modulo
        }
        BinOperator::Pow => return float_pow(a, b),
        _ => return Err(PyException::type_error("unsupported operator")),
    }))
}

/// `v ** w` of two floats.
fn float_pow(mut iv: f64, iw: f64) -> PyResult<PyValue> {
    if iw == 0.0 {
        return Ok(PyValue::float(1.0));
    }
    if iv.is_nan() {
        return Ok(PyValue::float(iv));
    }
    if iw.is_nan() {
        return Ok(PyValue::float(if iv == 1.0 { 1.0 } else { iw }));
    }
    if iw.is_infinite() {
        iv = iv.abs();
        return Ok(PyValue::float(if iv == 1.0 {
            1.0
        } else if (iw > 0.0) == (iv > 1.0) {
            iw.abs()
        } else {
            0.0
        }));
    }
    if iv.is_infinite() {
        let odd = is_odd_integer(iw);
        return Ok(PyValue::float(if iw > 0.0 {
            if odd {
                iv
            } else {
                iv.abs()
            }
        } else if odd {
            0.0f64.copysign(iv)
        } else {
            0.0
        }));
    }
    if iv == 0.0 {
        if iw < 0.0 {
            return Err(PyException::zero_division("0.0 cannot be raised to a negative power"));
        }
        return Ok(PyValue::float(if is_odd_integer(iw) { iv } else { 0.0 }));
    }
    let mut negate_result = false;
    if iv < 0.0 {
        if iw != iw.floor() {
            // A negative number raised to a fractional power is complex.
            let (real, imag) = complex_pow((iv, 0.0), (iw, 0.0))?;
            return Ok(PyValue::Complex(real, imag));
        }
        iv = -iv;
        negate_result = is_odd_integer(iw);
    }
    if iv == 1.0 {
        return Ok(PyValue::float(if negate_result { -1.0 } else { 1.0 }));
    }
    let mut ix = iv.powf(iw);
    if ix.is_infinite() {
        // The C library reports a result out of range; Python raises it with the text of the C error.
        return Err(PyException::overflow_error("(34, 'Numerical result out of range')"));
    }
    if negate_result {
        ix = -ix;
    }
    Ok(PyValue::float(ix))
}

fn complex_prod(a: (f64, f64), b: (f64, f64)) -> (f64, f64) {
    (a.0 * b.0 - a.1 * b.1, a.0 * b.1 + a.1 * b.0)
}

/// Quotient of two complex numbers; None for a division by zero.
fn complex_quot(a: (f64, f64), b: (f64, f64)) -> Option<(f64, f64)> {
    let abs_breal = b.0.abs();
    let abs_bimag = b.1.abs();
    if abs_breal >= abs_bimag {
        if abs_breal == 0.0 {
            return None;
        }
        let ratio = b.1 / b.0;
        let denom = b.0 + b.1 * ratio;
        Some(((a.0 + a.1 * ratio) / denom, (a.1 - a.0 * ratio) / denom))
    } else if abs_bimag >= abs_breal {
        let ratio = b.0 / b.1;
        let denom = b.0 * ratio + b.1;
        Some(((a.0 * ratio + a.1) / denom, (a.1 * ratio - a.0) / denom))
    } else {
        Some((f64::NAN, f64::NAN))
    }
}

/// `a ** b` of two complex numbers.
fn complex_pow(a: (f64, f64), b: (f64, f64)) -> PyResult<(f64, f64)> {
    // A domain error of the C library: a zero base with a negative or complex power, and an angle that is
    // no number.
    let mut domain_error = false;
    let p = if b.1 == 0.0 && b.0 == b.0.floor() && b.0.abs() <= 100.0 {
        let n = b.0 as i64;
        let powu = |n: i64| {
            let mut r = (1.0, 0.0);
            let mut p = a;
            let mut mask: i64 = 1;
            while mask > 0 && n >= mask {
                if n & mask != 0 {
                    r = complex_prod(r, p);
                }
                mask <<= 1;
                p = complex_prod(p, p);
            }
            r
        };
        if n > 0 {
            powu(n)
        } else {
            match complex_quot((1.0, 0.0), powu(-n)) {
                Some(quotient) => quotient,
                None => {
                    domain_error = true;
                    (0.0, 0.0)
                }
            }
        }
    } else if b.0 == 0.0 && b.1 == 0.0 {
        (1.0, 0.0)
    } else if a.0 == 0.0 && a.1 == 0.0 {
        if b.1 != 0.0 || b.0 < 0.0 {
            domain_error = true;
        }
        (0.0, 0.0)
    } else {
        let vabs = a.0.hypot(a.1);
        let mut len = vabs.powf(b.0);
        let at = a.1.atan2(a.0);
        let mut phase = at * b.0;
        if b.1 != 0.0 {
            len /= (at * b.1).exp();
            phase += b.1 * vabs.ln();
        }
        // The cosine and the sine of an infinite angle are a domain error.
        domain_error = phase.is_infinite();
        (len * phase.cos(), len * phase.sin())
    };
    if domain_error {
        return Err(PyException::zero_division("0.0 to a negative or complex power"));
    }
    if p.0.is_infinite() || p.1.is_infinite() {
        return Err(PyException::overflow_error("complex exponentiation"));
    }
    Ok(p)
}

fn complex_arithmetic(op: BinOperator, a: (f64, f64), b: (f64, f64)) -> PyResult<PyValue> {
    let (real, imag) = match op {
        BinOperator::Add => (a.0 + b.0, a.1 + b.1),
        BinOperator::Sub => (a.0 - b.0, a.1 - b.1),
        BinOperator::Mult => complex_prod(a, b),
        BinOperator::Div => complex_quot(a, b).ok_or_else(|| PyException::zero_division("complex division by zero"))?,
        BinOperator::Pow => complex_pow(a, b)?,
        _ => return Err(PyException::type_error("unsupported operator")),
    };
    Ok(PyValue::Complex(real, imag))
}

/// `abs(z)` of a complex number.
pub(crate) fn complex_abs(real: f64, imag: f64) -> PyResult<f64> {
    if !real.is_finite() || !imag.is_finite() {
        if real.is_infinite() {
            return Ok(real.abs());
        }
        if imag.is_infinite() {
            return Ok(imag.abs());
        }
        return Ok(f64::NAN);
    }
    let result = real.hypot(imag);
    if !result.is_finite() {
        return Err(PyException::overflow_error("absolute value too large"));
    }
    Ok(result)
}

/// A sequence repeated `count` times.
fn sequence_repeat(sequence: &PyValue, count: &PyValue) -> PyResult<PyValue> {
    let Some(count) = count.as_int() else {
        return Err(PyException::type_error(format!(
            "can't multiply sequence by non-int of type '{}'",
            count.type_name()
        )));
    };
    let Some(count) = count.to_i64() else {
        return Err(PyException::overflow_error(
            "cannot fit 'int' into an index-sized integer",
        ));
    };
    // An empty sequence stays empty, however often it is repeated.
    let count = if sequence.sequence_len() == Some(0) {
        0
    } else {
        count.max(0) as usize
    };
    let too_long = || PyException::new("MemoryError", "");
    Ok(match sequence {
        PyValue::Str(text) => {
            text.len()
                .checked_mul(count)
                .filter(|size| *size < (1 << 40))
                .ok_or_else(too_long)?;
            PyValue::str(text.repeat(count))
        }
        PyValue::List(items) => {
            items
                .len()
                .checked_mul(count)
                .filter(|size| *size < (1 << 32))
                .ok_or_else(too_long)?;
            let mut repeated = Vec::with_capacity(items.len() * count);
            for _ in 0..count {
                repeated.extend(items.iter().cloned());
            }
            PyValue::list(repeated)
        }
        PyValue::Tuple(items) => {
            // A tuple repeated once is the tuple itself.
            if count == 1 {
                return Ok(sequence.clone());
            }
            items
                .len()
                .checked_mul(count)
                .filter(|size| *size < (1 << 32))
                .ok_or_else(too_long)?;
            let mut repeated = Vec::with_capacity(items.len() * count);
            for _ in 0..count {
                repeated.extend(items.iter().cloned());
            }
            PyValue::tuple(repeated)
        }
        _ => return Err(PyException::type_error("not a sequence")),
    })
}

fn is_sequence(value: &PyValue) -> bool {
    matches!(value, PyValue::Str(_) | PyValue::List(_) | PyValue::Tuple(_))
}

/// `left + right` of a sequence on the left.
fn sequence_concat(left: &PyValue, right: &PyValue) -> PyResult<PyValue> {
    match (left, right) {
        (PyValue::Str(a), PyValue::Str(b)) => {
            let mut joined = String::with_capacity(a.len() + b.len());
            joined.push_str(a);
            joined.push_str(b);
            Ok(PyValue::str(joined))
        }
        (PyValue::List(a), PyValue::List(b)) => {
            let mut joined = Vec::with_capacity(a.len() + b.len());
            joined.extend(a.iter().cloned());
            joined.extend(b.iter().cloned());
            Ok(PyValue::list(joined))
        }
        (PyValue::Tuple(a), PyValue::Tuple(b)) => {
            // An empty tuple adds nothing: the other tuple is the result.
            if a.is_empty() {
                return Ok(right.clone());
            }
            if b.is_empty() {
                return Ok(left.clone());
            }
            let mut joined = Vec::with_capacity(a.len() + b.len());
            joined.extend(a.iter().cloned());
            joined.extend(b.iter().cloned());
            Ok(PyValue::tuple(joined))
        }
        _ => Err(PyException::type_error(format!(
            "can only concatenate {} (not \"{}\") to {}",
            left.type_name(),
            right.type_name(),
            left.type_name()
        ))),
    }
}

/// `left <op> right` of the arithmetic operators `+ - * / // % **`.
pub(crate) fn binary_op(op: BinOperator, left: &PyValue, right: &PyValue) -> PyResult<PyValue> {
    if let (Some(a), Some(b)) = (left.num(), right.num()) {
        return match (&a, &b) {
            (Num::Int(x), Num::Int(y)) => int_arithmetic(op, x, y),
            (Num::Complex(..), _) | (_, Num::Complex(..)) => {
                if matches!(op, BinOperator::FloorDiv | BinOperator::Mod) {
                    return Err(unsupported(op, left, right));
                }
                complex_arithmetic(op, to_complex(&a)?, to_complex(&b)?)
            }
            _ => float_arithmetic(op, to_double(&a)?, to_double(&b)?),
        };
    }
    match op {
        BinOperator::Add if is_sequence(left) => sequence_concat(left, right),
        BinOperator::Mult if is_sequence(left) => sequence_repeat(left, right),
        BinOperator::Mult if is_sequence(right) => sequence_repeat(right, left),
        _ => Err(unsupported(op, left, right)),
    }
}

/// `-operand`.
pub(crate) fn negative(operand: &PyValue) -> PyResult<PyValue> {
    match operand.num() {
        Some(Num::Int(value)) => Ok(PyValue::Int(value.neg())),
        Some(Num::Float(value)) => Ok(PyValue::float(-value)),
        Some(Num::Complex(real, imag)) => Ok(PyValue::Complex(-real, -imag)),
        None => Err(PyException::type_error(format!(
            "bad operand type for unary -: '{}'",
            operand.type_name()
        ))),
    }
}

/// `+operand`.
pub(crate) fn positive(operand: &PyValue) -> PyResult<PyValue> {
    match operand {
        PyValue::Bool(value) => Ok(PyValue::int(*value as i64)),
        PyValue::Int(_) | PyValue::Float(_) | PyValue::Complex(..) => Ok(operand.clone()),
        _ => Err(PyException::type_error(format!(
            "bad operand type for unary +: '{}'",
            operand.type_name()
        ))),
    }
}

// -------------------------------------------------------------------------------------------------------------
// Comparisons

/// Order of two real numbers; None when one is a NaN.
fn real_order(a: &Num, b: &Num) -> Option<Ordering> {
    match (a, b) {
        (Num::Int(x), Num::Int(y)) => Some(x.as_ref().cmp(y.as_ref())),
        (Num::Float(x), Num::Float(y)) => x.partial_cmp(y),
        (Num::Int(x), Num::Float(y)) => x.cmp_f64(*y),
        (Num::Float(x), Num::Int(y)) => y.cmp_f64(*x).map(Ordering::reverse),
        _ => None,
    }
}

/// `a == b`.
pub(crate) fn equal(a: &PyValue, b: &PyValue) -> bool {
    if let (Some(x), Some(y)) = (a.num(), b.num()) {
        return match (&x, &y) {
            (Num::Complex(ar, ai), Num::Complex(br, bi)) => ar == br && ai == bi,
            (Num::Complex(real, imag), other) | (other, Num::Complex(real, imag)) => {
                *imag == 0.0 && real_order(&Num::Float(*real), other) == Some(Ordering::Equal)
            }
            _ => real_order(&x, &y) == Some(Ordering::Equal),
        };
    }
    match (a, b) {
        (PyValue::None, PyValue::None) | (PyValue::Module, PyValue::Module) => true,
        (PyValue::Str(x), PyValue::Str(y)) => x == y,
        (PyValue::List(x), PyValue::List(y)) | (PyValue::Tuple(x), PyValue::Tuple(y)) => {
            x.len() == y.len() && (Arc::ptr_eq(x, y) || x.iter().zip(y.iter()).all(|(v, w)| equal_item(v, w)))
        }
        (PyValue::Function(x), PyValue::Function(y)) => x == y,
        _ => false,
    }
}

/// Equality of two items of a container: the same object is equal to itself.
fn equal_item(a: &PyValue, b: &PyValue) -> bool {
    a.identical(b) || equal(a, b)
}

fn compare_symbol(op: CmpOperator) -> &'static str {
    match op {
        CmpOperator::Lt => "<",
        CmpOperator::LtE => "<=",
        CmpOperator::Gt => ">",
        CmpOperator::GtE => ">=",
        CmpOperator::Eq => "==",
        CmpOperator::NotEq => "!=",
        CmpOperator::Is => "is",
        CmpOperator::IsNot => "is not",
        CmpOperator::In => "in",
        CmpOperator::NotIn => "not in",
    }
}

fn order_holds(op: CmpOperator, order: Option<Ordering>) -> bool {
    matches!(
        (op, order),
        (CmpOperator::Lt, Some(Ordering::Less))
            | (CmpOperator::LtE, Some(Ordering::Less | Ordering::Equal))
            | (CmpOperator::Gt, Some(Ordering::Greater))
            | (CmpOperator::GtE, Some(Ordering::Greater | Ordering::Equal))
    )
}

/// `a <op> b` of the operators `== != < <= > >=`.
pub(crate) fn rich_compare(op: CmpOperator, a: &PyValue, b: &PyValue) -> PyResult<bool> {
    match op {
        CmpOperator::Eq => return Ok(equal(a, b)),
        CmpOperator::NotEq => return Ok(!equal(a, b)),
        _ => {}
    }
    let unordered = || {
        PyException::type_error(format!(
            "'{}' not supported between instances of '{}' and '{}'",
            compare_symbol(op),
            a.type_name(),
            b.type_name()
        ))
    };
    if let (Some(x), Some(y)) = (a.num(), b.num()) {
        if matches!(x, Num::Complex(..)) || matches!(y, Num::Complex(..)) {
            return Err(unordered());
        }
        return Ok(order_holds(op, real_order(&x, &y)));
    }
    match (a, b) {
        (PyValue::Str(x), PyValue::Str(y)) => Ok(order_holds(op, Some(x.as_ref().cmp(y.as_ref())))),
        (PyValue::List(x), PyValue::List(y)) | (PyValue::Tuple(x), PyValue::Tuple(y)) => {
            let shared = x.len().min(y.len());
            let differing = if Arc::ptr_eq(x, y) {
                shared
            } else {
                (0..shared)
                    .find(|index| !equal_item(&x[*index], &y[*index]))
                    .unwrap_or(shared)
            };
            if differing >= shared {
                return Ok(order_holds(op, Some(x.len().cmp(&y.len()))));
            }
            rich_compare(op, &x[differing], &y[differing])
        }
        _ => Err(unordered()),
    }
}
