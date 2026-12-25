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

//! The members of the Python module `math` an expression may use, with the argument handling and the error
//! rules of CPython 3.12 around the functions of the C library.

use super::bigint::BigInt;
use super::builtins::{check_positional, no_keywords, one_argument, unpack_keywords, ArgSpec, Callable, Kwargs};
use super::object::{as_double, as_index, float_to_int, int_to_float, PyValue};
use super::{PyException, PyResult};

/// The functions of the C library the standard library of Rust computes by a formula of its own; Python
/// calls the C library, and the last digit of a result differs between the two.
mod libm {
    extern "C" {
        pub fn asinh(x: f64) -> f64;
        pub fn acosh(x: f64) -> f64;
        pub fn atanh(x: f64) -> f64;
    }
}

fn asinh(x: f64) -> f64 {
    // SAFETY: a function of the C mathematical library, linked with the standard library, of one float.
    unsafe { libm::asinh(x) }
}

fn acosh(x: f64) -> f64 {
    // SAFETY: as for `asinh`.
    unsafe { libm::acosh(x) }
}

fn atanh(x: f64) -> f64 {
    // SAFETY: as for `asinh`.
    unsafe { libm::atanh(x) }
}

macro_rules! math_functions {
    ($($variant:ident => $name:literal,)*) => {
        /// A function of `math` an expression may call.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum MathFunction {
            $($variant,)*
        }

        impl MathFunction {
            /// Name of the function in the module.
            pub(crate) fn name(self) -> &'static str {
                match self {
                    $(MathFunction::$variant => $name,)*
                }
            }

            fn from_name(name: &str) -> Option<MathFunction> {
                match name {
                    $($name => Some(MathFunction::$variant),)*
                    _ => None,
                }
            }
        }
    };
}

math_functions! {
    Sin => "sin",
    Cos => "cos",
    Tan => "tan",
    Asin => "asin",
    Acos => "acos",
    Atan => "atan",
    Atan2 => "atan2",
    Sinh => "sinh",
    Cosh => "cosh",
    Tanh => "tanh",
    Asinh => "asinh",
    Acosh => "acosh",
    Atanh => "atanh",
    Sqrt => "sqrt",
    Isqrt => "isqrt",
    Exp => "exp",
    Expm1 => "expm1",
    Log => "log",
    Log1p => "log1p",
    Log2 => "log2",
    Log10 => "log10",
    Pow => "pow",
    Floor => "floor",
    Ceil => "ceil",
    Trunc => "trunc",
    Fabs => "fabs",
    Fmod => "fmod",
    Remainder => "remainder",
    Modf => "modf",
    Hypot => "hypot",
    Dist => "dist",
    Radians => "radians",
    Degrees => "degrees",
    Copysign => "copysign",
    Gcd => "gcd",
    Lcm => "lcm",
    Isclose => "isclose",
    Isfinite => "isfinite",
    Isinf => "isinf",
    Isnan => "isnan",
}

/// `getattr(math, name)` for a name of SAFE_MATH_NAMES; None for any other name.
pub(crate) fn attribute(name: &str) -> Option<PyValue> {
    Some(match name {
        "pi" => PyValue::float(std::f64::consts::PI),
        "e" => PyValue::float(std::f64::consts::E),
        "tau" => PyValue::float(std::f64::consts::TAU),
        "inf" => PyValue::float(f64::INFINITY),
        "nan" => PyValue::math_nan(),
        other => PyValue::Function(Callable::Math(MathFunction::from_name(other)?)),
    })
}

fn domain_error() -> PyException {
    PyException::value_error("math domain error")
}

fn range_error() -> PyException {
    PyException::overflow_error("math range error")
}

/// A function of one float: a NaN from a number is a domain error, an infinity from a finite number is a
/// range error where the function can overflow and a domain error where it has a pole.
fn math_1(arg: &PyValue, func: fn(f64) -> f64, can_overflow: bool) -> PyResult<PyValue> {
    let x = as_double(arg)?;
    let r = func(x);
    if r.is_nan() && !x.is_nan() {
        return Err(domain_error());
    }
    if r.is_infinite() && x.is_finite() {
        return Err(if can_overflow { range_error() } else { domain_error() });
    }
    Ok(PyValue::float(r))
}

/// A function of two floats, with the same rules.
fn math_2(name: &str, args: &[PyValue], func: fn(f64, f64) -> f64) -> PyResult<PyValue> {
    check_positional(name, args.len(), 2, 2)?;
    let x = as_double(&args[0])?;
    let y = as_double(&args[1])?;
    let r = func(x, y);
    if r.is_nan() {
        if !x.is_nan() && !y.is_nan() {
            return Err(domain_error());
        }
    } else if r.is_infinite() && x.is_finite() && y.is_finite() {
        return Err(range_error());
    }
    Ok(PyValue::float(r))
}

fn m_atan2(y: f64, x: f64) -> f64 {
    use std::f64::consts::PI;
    if x.is_nan() || y.is_nan() {
        return f64::NAN;
    }
    if y.is_infinite() {
        if x.is_infinite() {
            return if x.is_sign_positive() {
                (0.25 * PI).copysign(y)
            } else {
                (0.75 * PI).copysign(y)
            };
        }
        return (0.5 * PI).copysign(y);
    }
    if x.is_infinite() || y == 0.0 {
        return if x.is_sign_positive() {
            0.0f64.copysign(y)
        } else {
            PI.copysign(y)
        };
    }
    y.atan2(x)
}

fn m_remainder(x: f64, y: f64) -> f64 {
    if x.is_finite() && y.is_finite() {
        if y == 0.0 {
            return f64::NAN;
        }
        let absx = x.abs();
        let absy = y.abs();
        let m = absx % absy;
        let c = absy - m;
        let r = if m < c {
            m
        } else if m > c {
            -c
        } else {
            m - 2.0 * ((0.5 * (absx - m)) % absy)
        };
        return 1.0f64.copysign(x) * r;
    }
    if x.is_nan() {
        return x;
    }
    if y.is_nan() {
        return y;
    }
    if x.is_infinite() {
        return f64::NAN;
    }
    x
}

/// A logarithm with the special cases Python settles before the C library.
fn m_log(x: f64, func: fn(f64) -> f64) -> f64 {
    if x.is_finite() {
        if x > 0.0 {
            func(x)
        } else if x == 0.0 {
            f64::NEG_INFINITY
        } else {
            f64::NAN
        }
    } else if x.is_nan() || x > 0.0 {
        x
    } else {
        f64::NAN
    }
}

/// A logarithm of an int of any size or of a float.
fn loghelper(arg: &PyValue, func: fn(f64) -> f64) -> PyResult<PyValue> {
    if let Some(value) = arg.as_int() {
        if value.is_zero() || value.is_negative() {
            return Err(domain_error());
        }
        let result = match value.to_f64() {
            Some(x) => m_log(x, func),
            None => {
                // The int is beyond the floats: its logarithm is that of its leading bits plus that of
                // the power of two they are scaled by.
                let (x, e) = value.frexp();
                func(x) + func(2.0) * (e as f64)
            }
        };
        return Ok(PyValue::float(result));
    }
    let x = as_double(arg)?;
    let r = m_log(x, func);
    if (r.is_nan() && !x.is_nan()) || (r.is_infinite() && x.is_finite()) {
        return Err(domain_error());
    }
    Ok(PyValue::float(r))
}

fn math_pow(x: f64, y: f64) -> PyResult<f64> {
    if !x.is_finite() || !y.is_finite() {
        let r = if x.is_nan() {
            if y == 0.0 {
                1.0
            } else {
                x
            }
        } else if y.is_nan() {
            if x == 1.0 {
                1.0
            } else {
                y
            }
        } else if x.is_infinite() {
            let odd_y = y.is_finite() && (y.abs() % 2.0) == 1.0;
            if y > 0.0 {
                if odd_y {
                    x
                } else {
                    x.abs()
                }
            } else if y == 0.0 {
                1.0
            } else if odd_y {
                0.0f64.copysign(x)
            } else {
                0.0
            }
        } else if x.abs() == 1.0 {
            1.0
        } else if y > 0.0 && x.abs() > 1.0 {
            y
        } else if y < 0.0 && x.abs() < 1.0 {
            -y
        } else {
            0.0
        };
        return Ok(r);
    }
    let r = x.powf(y);
    if r.is_nan() {
        return Err(domain_error());
    }
    if r.is_infinite() {
        return Err(if x == 0.0 { domain_error() } else { range_error() });
    }
    Ok(r)
}

/// Exponent `e` of a positive float `m * 2**e` with `m` in [0.5, 1).
fn frexp_exponent(x: f64) -> i32 {
    let bits = x.to_bits();
    let biased = ((bits >> 52) & 0x7ff) as i32;
    if biased == 0 {
        let fraction = bits & ((1u64 << 52) - 1);
        // A subnormal: the leading bit of the fraction sets the exponent.
        -1010 - fraction.leading_zeros() as i32
    } else {
        biased - 1022
    }
}

fn ldexp_one(exponent: i32) -> f64 {
    super::bigint::ldexp(1.0, i64::from(exponent))
}

/// Euclidean norm of non-negative floats whose maximum is `max`, to the last bit as CPython computes it.
fn vector_norm(vec: &mut [f64], max: f64, found_nan: bool) -> f64 {
    if max.is_infinite() {
        return max;
    }
    if found_nan {
        return f64::NAN;
    }
    if max == 0.0 || vec.len() <= 1 {
        return max;
    }
    let max_e = frexp_exponent(max);
    if max_e < -1023 {
        for x in vec.iter_mut() {
            *x /= f64::MIN_POSITIVE;
        }
        return f64::MIN_POSITIVE * vector_norm(vec, max / f64::MIN_POSITIVE, found_nan);
    }
    let scale = ldexp_one(-max_e);
    let mut csum = 1.0;
    let mut frac1 = 0.0;
    let mut frac2 = 0.0;
    // The product of two floats as a float and its rounding error; the sum likewise.
    let dl_mul = |x: f64, y: f64| {
        let z = x * y;
        (z, x.mul_add(y, -z))
    };
    let dl_fast_sum = |a: f64, b: f64| {
        let x = a + b;
        (x, (a - x) + b)
    };
    for x in vec.iter() {
        let x = *x * scale;
        let pr = dl_mul(x, x);
        let sm = dl_fast_sum(csum, pr.0);
        csum = sm.0;
        frac1 += pr.1;
        frac2 += sm.1;
    }
    let mut h = (csum - 1.0 + (frac1 + frac2)).sqrt();
    let pr = dl_mul(-h, h);
    let sm = dl_fast_sum(csum, pr.0);
    csum = sm.0;
    frac1 += pr.1;
    frac2 += sm.1;
    let x = csum - 1.0 + (frac1 + frac2);
    h += x / (2.0 * h);
    h / scale
}

/// The float of a coordinate.
fn coordinate(item: &PyValue) -> PyResult<f64> {
    match item {
        PyValue::Float(x) => Ok(*x),
        PyValue::Int(x) => int_to_float(x),
        other => as_double(other),
    }
}

fn math_hypot(args: &[PyValue]) -> PyResult<PyValue> {
    let mut max = 0.0;
    let mut found_nan = false;
    let mut coordinates = Vec::with_capacity(args.len());
    for item in args {
        let x = coordinate(item)?.abs();
        coordinates.push(x);
        found_nan |= x.is_nan();
        if x > max {
            max = x;
        }
    }
    Ok(PyValue::float(vector_norm(&mut coordinates, max, found_nan)))
}

fn math_dist(args: &[PyValue]) -> PyResult<PyValue> {
    check_positional("dist", args.len(), 2, 2)?;
    let p = args[0].iterate()?;
    let q = args[1].iterate()?;
    if p.len() != q.len() {
        return Err(PyException::value_error(
            "both points must have the same number of dimensions",
        ));
    }
    let mut max = 0.0;
    let mut found_nan = false;
    let mut diffs = Vec::with_capacity(p.len());
    for (pi, qi) in p.iter().zip(q.iter()) {
        let px = coordinate(pi)?;
        let qx = coordinate(qi)?;
        let x = (px - qx).abs();
        diffs.push(x);
        found_nan |= x.is_nan();
        if x > max {
            max = x;
        }
    }
    Ok(PyValue::float(vector_norm(&mut diffs, max, found_nan)))
}

const ISCLOSE_SPEC: ArgSpec = ArgSpec {
    fname: "isclose",
    keywords: &["a", "b", "rel_tol", "abs_tol"],
    posonly: 0,
    minpos: 2,
    maxpos: 2,
};

fn math_isclose(args: &[PyValue], kwargs: &Kwargs) -> PyResult<PyValue> {
    let bound = unpack_keywords(&ISCLOSE_SPEC, args, kwargs)?;
    let number = |index: usize, default: f64| match &bound[index] {
        Some(value) => as_double(value),
        None => Ok(default),
    };
    let a = number(0, 0.0)?;
    let b = number(1, 0.0)?;
    let rel_tol = number(2, 1e-09)?;
    let abs_tol = number(3, 0.0)?;
    if rel_tol < 0.0 || abs_tol < 0.0 {
        return Err(PyException::value_error("tolerances must be non-negative"));
    }
    if a == b {
        return Ok(PyValue::Bool(true));
    }
    if a.is_infinite() || b.is_infinite() {
        return Ok(PyValue::Bool(false));
    }
    let diff = (b - a).abs();
    Ok(PyValue::Bool(
        diff <= (rel_tol * b).abs() || diff <= (rel_tol * a).abs() || diff <= abs_tol,
    ))
}

fn math_gcd(args: &[PyValue]) -> PyResult<PyValue> {
    let Some(first) = args.first() else {
        return Ok(PyValue::int(0));
    };
    let mut result = as_index(first)?;
    if args.len() == 1 {
        return Ok(PyValue::Int(result.abs()));
    }
    for arg in &args[1..] {
        let x = as_index(arg)?;
        result = result.gcd(&x);
    }
    Ok(PyValue::Int(result))
}

fn math_lcm(args: &[PyValue]) -> PyResult<PyValue> {
    let Some(first) = args.first() else {
        return Ok(PyValue::int(1));
    };
    let mut result = as_index(first)?;
    if args.len() == 1 {
        return Ok(PyValue::Int(result.abs()));
    }
    for arg in &args[1..] {
        let x = as_index(arg)?;
        if result.is_zero() {
            continue;
        }
        if x.is_zero() {
            result = BigInt::zero();
            continue;
        }
        let g = result.gcd(&x);
        let f = result
            .divmod(&g)
            .map(|(quotient, _)| quotient)
            .unwrap_or_else(BigInt::zero);
        result = f.mul(&x).abs();
    }
    Ok(PyValue::Int(result))
}

/// `math.<function>(*args, **kwargs)`.
pub(crate) fn call(function: MathFunction, args: &[PyValue], kwargs: &Kwargs) -> PyResult<PyValue> {
    use MathFunction as F;
    let name = format!("math.{}", function.name());
    if function == F::Isclose {
        return math_isclose(args, kwargs);
    }
    // The functions below take no keyword; those of one argument check their count themselves.
    let one = || one_argument(&name, args, kwargs);
    let many = || no_keywords(&name, kwargs);
    match function {
        F::Sin => math_1(one()?, f64::sin, false),
        F::Cos => math_1(one()?, f64::cos, false),
        F::Tan => math_1(one()?, f64::tan, false),
        F::Asin => math_1(one()?, f64::asin, false),
        F::Acos => math_1(one()?, f64::acos, false),
        F::Atan => math_1(one()?, f64::atan, false),
        F::Sinh => math_1(one()?, f64::sinh, true),
        F::Cosh => math_1(one()?, f64::cosh, true),
        F::Tanh => math_1(one()?, f64::tanh, false),
        F::Asinh => math_1(one()?, asinh, false),
        F::Acosh => math_1(one()?, acosh, false),
        F::Atanh => math_1(one()?, atanh, false),
        F::Sqrt => math_1(one()?, f64::sqrt, false),
        F::Exp => math_1(one()?, f64::exp, true),
        F::Expm1 => math_1(one()?, f64::exp_m1, true),
        F::Log1p => math_1(one()?, f64::ln_1p, false),
        F::Fabs => math_1(one()?, f64::abs, false),
        F::Log2 => loghelper(one()?, f64::log2),
        F::Log10 => loghelper(one()?, f64::log10),
        F::Log => {
            many()?;
            check_positional("log", args.len(), 1, 2)?;
            let num = loghelper(&args[0], f64::ln)?;
            if args.len() == 1 {
                return Ok(num);
            }
            let den = loghelper(&args[1], f64::ln)?;
            match (num, den) {
                (PyValue::Float(_), PyValue::Float(den)) if den == 0.0 => {
                    Err(PyException::zero_division("float division by zero"))
                }
                (PyValue::Float(num), PyValue::Float(den)) => Ok(PyValue::float(num / den)),
                _ => Err(domain_error()),
            }
        }
        F::Atan2 => {
            many()?;
            math_2("atan2", args, m_atan2)
        }
        F::Copysign => {
            many()?;
            math_2("copysign", args, f64::copysign)
        }
        F::Remainder => {
            many()?;
            math_2("remainder", args, m_remainder)
        }
        F::Fmod => {
            many()?;
            check_positional("fmod", args.len(), 2, 2)?;
            let x = as_double(&args[0])?;
            let y = as_double(&args[1])?;
            if y.is_infinite() && x.is_finite() {
                return Ok(PyValue::float(x));
            }
            let r = x % y;
            if r.is_nan() && !x.is_nan() && !y.is_nan() {
                return Err(domain_error());
            }
            Ok(PyValue::float(r))
        }
        F::Pow => {
            many()?;
            check_positional("pow", args.len(), 2, 2)?;
            let x = as_double(&args[0])?;
            let y = as_double(&args[1])?;
            Ok(PyValue::float(math_pow(x, y)?))
        }
        F::Hypot => {
            many()?;
            math_hypot(args)
        }
        F::Dist => {
            many()?;
            math_dist(args)
        }
        F::Gcd => {
            many()?;
            math_gcd(args)
        }
        F::Lcm => {
            many()?;
            math_lcm(args)
        }
        F::Floor | F::Ceil => {
            let arg = one()?;
            match arg {
                PyValue::Int(_) | PyValue::Bool(_) => Ok(PyValue::Int(as_index(arg)?)),
                other => {
                    let x = as_double(other)?;
                    let rounded = if function == F::Floor { x.floor() } else { x.ceil() };
                    Ok(PyValue::Int(float_to_int(rounded)?))
                }
            }
        }
        F::Trunc => {
            let arg = one()?;
            match arg {
                PyValue::Int(_) | PyValue::Bool(_) => Ok(PyValue::Int(as_index(arg)?)),
                PyValue::Float(x) => Ok(PyValue::Int(float_to_int(*x)?)),
                other => Err(PyException::type_error(format!(
                    "type {} doesn't define __trunc__ method",
                    other.type_name()
                ))),
            }
        }
        F::Modf => {
            let x = as_double(one()?)?;
            let (fractional, integral) = if x.is_infinite() {
                (0.0f64.copysign(x), x)
            } else if x.is_nan() {
                (x, x)
            } else {
                let integral = x.trunc();
                let fractional = if integral == x {
                    0.0f64.copysign(x)
                } else {
                    x - integral
                };
                (fractional, integral)
            };
            Ok(PyValue::tuple(vec![
                PyValue::float(fractional),
                PyValue::float(integral),
            ]))
        }
        F::Radians => Ok(PyValue::float(as_double(one()?)? * (std::f64::consts::PI / 180.0))),
        F::Degrees => Ok(PyValue::float(as_double(one()?)? * (180.0 / std::f64::consts::PI))),
        F::Isfinite => Ok(PyValue::Bool(as_double(one()?)?.is_finite())),
        F::Isinf => Ok(PyValue::Bool(as_double(one()?)?.is_infinite())),
        F::Isnan => Ok(PyValue::Bool(as_double(one()?)?.is_nan())),
        F::Isqrt => {
            let n = as_index(one()?)?;
            if n.is_negative() {
                return Err(PyException::value_error("isqrt() argument must be nonnegative"));
            }
            Ok(PyValue::Int(n.isqrt()))
        }
        F::Isclose => math_isclose(args, kwargs),
    }
}
