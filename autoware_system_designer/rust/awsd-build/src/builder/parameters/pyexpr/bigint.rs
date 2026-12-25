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

//! Integers of any size, with the arithmetic of the Python `int`: floor division, the sign of the modulo, and
//! conversions to and from a float that round as Python rounds.

use std::cmp::Ordering;

/// A signed integer of any size: sign and magnitude, the magnitude in 32-bit limbs from the lowest.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct BigInt {
    negative: bool,
    /// No limb of value zero at the top; zero is the empty magnitude with no sign.
    mag: Vec<u32>,
}

/// Why a division has no result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DivError {
    ZeroDivision,
    Overflow,
}

fn trim(mag: &mut Vec<u32>) {
    while mag.last() == Some(&0) {
        mag.pop();
    }
}

fn mag_cmp(a: &[u32], b: &[u32]) -> Ordering {
    if a.len() != b.len() {
        return a.len().cmp(&b.len());
    }
    for (x, y) in a.iter().rev().zip(b.iter().rev()) {
        if x != y {
            return x.cmp(y);
        }
    }
    Ordering::Equal
}

fn mag_add(a: &[u32], b: &[u32]) -> Vec<u32> {
    let (long, short) = if a.len() >= b.len() { (a, b) } else { (b, a) };
    let mut out = Vec::with_capacity(long.len() + 1);
    let mut carry = 0u64;
    for (index, limb) in long.iter().enumerate() {
        let sum = *limb as u64 + short.get(index).copied().unwrap_or(0) as u64 + carry;
        out.push(sum as u32);
        carry = sum >> 32;
    }
    if carry != 0 {
        out.push(carry as u32);
    }
    out
}

/// `a - b` for `a >= b`.
fn mag_sub(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len());
    let mut borrow = 0i64;
    for (index, limb) in a.iter().enumerate() {
        let mut diff = *limb as i64 - b.get(index).copied().unwrap_or(0) as i64 - borrow;
        if diff < 0 {
            diff += 1 << 32;
            borrow = 1;
        } else {
            borrow = 0;
        }
        out.push(diff as u32);
    }
    trim(&mut out);
    out
}

fn mag_mul(a: &[u32], b: &[u32]) -> Vec<u32> {
    if a.is_empty() || b.is_empty() {
        return Vec::new();
    }
    let mut out = vec![0u32; a.len() + b.len()];
    for (i, x) in a.iter().enumerate() {
        if *x == 0 {
            continue;
        }
        let mut carry = 0u64;
        for (j, y) in b.iter().enumerate() {
            let cur = out[i + j] as u64 + (*x as u64) * (*y as u64) + carry;
            out[i + j] = cur as u32;
            carry = cur >> 32;
        }
        let mut k = i + b.len();
        while carry != 0 {
            let cur = out[k] as u64 + carry;
            out[k] = cur as u32;
            carry = cur >> 32;
            k += 1;
        }
    }
    trim(&mut out);
    out
}

/// Quotient and remainder of a magnitude by one limb.
fn mag_divrem_small(a: &[u32], divisor: u32) -> (Vec<u32>, u32) {
    let mut out = vec![0u32; a.len()];
    let mut rem = 0u64;
    for index in (0..a.len()).rev() {
        let cur = (rem << 32) | a[index] as u64;
        out[index] = (cur / divisor as u64) as u32;
        rem = cur % divisor as u64;
    }
    trim(&mut out);
    (out, rem as u32)
}

fn mag_shl(a: &[u32], bits: u64) -> Vec<u32> {
    if a.is_empty() {
        return Vec::new();
    }
    let limbs = (bits / 32) as usize;
    let shift = (bits % 32) as u32;
    let mut out = vec![0u32; limbs];
    if shift == 0 {
        out.extend_from_slice(a);
    } else {
        let mut carry = 0u32;
        for limb in a {
            out.push((limb << shift) | carry);
            carry = limb >> (32 - shift);
        }
        if carry != 0 {
            out.push(carry);
        }
    }
    out
}

fn mag_shr(a: &[u32], bits: u64) -> Vec<u32> {
    let limbs = (bits / 32) as usize;
    let shift = (bits % 32) as u32;
    if limbs >= a.len() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(a.len() - limbs);
    for index in limbs..a.len() {
        let low = a[index] >> shift;
        let high = if shift == 0 {
            0
        } else {
            a.get(index + 1).map_or(0, |next| next << (32 - shift))
        };
        out.push(low | high);
    }
    trim(&mut out);
    out
}

fn mag_bit_length(a: &[u32]) -> u64 {
    match a.last() {
        None => 0,
        Some(top) => (a.len() as u64 - 1) * 32 + (32 - top.leading_zeros() as u64),
    }
}

/// Whether any of the lowest *bits* bits is set.
fn mag_low_bits_set(a: &[u32], bits: u64) -> bool {
    let limbs = (bits / 32) as usize;
    let shift = (bits % 32) as u32;
    if a.iter().take(limbs).any(|limb| *limb != 0) {
        return true;
    }
    shift != 0 && a.get(limbs).map_or(false, |limb| limb & ((1u32 << shift) - 1) != 0)
}

/// Quotient and remainder of magnitudes, the divisor not zero (Knuth, algorithm D).
fn mag_divrem(a: &[u32], b: &[u32]) -> (Vec<u32>, Vec<u32>) {
    if mag_cmp(a, b) == Ordering::Less {
        return (Vec::new(), a.to_vec());
    }
    if b.len() == 1 {
        let (quotient, rem) = mag_divrem_small(a, b[0]);
        let rem = if rem == 0 { Vec::new() } else { vec![rem] };
        return (quotient, rem);
    }
    let shift = b[b.len() - 1].leading_zeros() as u64;
    let v = mag_shl(b, shift);
    let mut u = mag_shl(a, shift);
    if u.len() == a.len() {
        u.push(0);
    }
    let n = v.len();
    let m = u.len() - n - 1;
    let mut q = vec![0u32; m + 1];
    let base = 1u64 << 32;
    for j in (0..=m).rev() {
        let numerator = ((u[j + n] as u64) << 32) | u[j + n - 1] as u64;
        let mut qhat = numerator / v[n - 1] as u64;
        let mut rhat = numerator % v[n - 1] as u64;
        while qhat >= base || qhat * v[n - 2] as u64 > ((rhat << 32) | u[j + n - 2] as u64) {
            qhat -= 1;
            rhat += v[n - 1] as u64;
            if rhat >= base {
                break;
            }
        }
        let mut borrow = 0i64;
        let mut carry = 0u64;
        for i in 0..n {
            let product = qhat * v[i] as u64 + carry;
            carry = product >> 32;
            let diff = u[i + j] as i64 - borrow - (product & 0xffff_ffff) as i64;
            if diff < 0 {
                u[i + j] = (diff + (1 << 32)) as u32;
                borrow = 1;
            } else {
                u[i + j] = diff as u32;
                borrow = 0;
            }
        }
        let diff = u[j + n] as i64 - borrow - carry as i64;
        if diff < 0 {
            u[j + n] = (diff + (1 << 32)) as u32;
            qhat -= 1;
            let mut carry = 0u64;
            for i in 0..n {
                let sum = u[i + j] as u64 + v[i] as u64 + carry;
                u[i + j] = sum as u32;
                carry = sum >> 32;
            }
            u[j + n] = (u[j + n] as u64 + carry) as u32;
        } else {
            u[j + n] = diff as u32;
        }
        q[j] = qhat as u32;
    }
    trim(&mut q);
    u.truncate(n);
    trim(&mut u);
    let rem = mag_shr(&u, shift);
    (q, rem)
}

/// `2 ** exponent` as a float, for an exponent a normal float has.
fn pow2(exponent: i64) -> f64 {
    f64::from_bits(((exponent + 1023) as u64) << 52)
}

/// `x * 2 ** exponent` without a rounding before the last step.
pub fn ldexp(x: f64, exponent: i64) -> f64 {
    if x == 0.0 || !x.is_finite() {
        return x;
    }
    let exponent = exponent.clamp(-4400, 4400);
    let mut result = x;
    let mut left = exponent;
    // Scale up first: a product in the normal range is exact, and only the last step may round.
    while left > 1000 {
        result *= pow2(1000);
        left -= 1000;
    }
    while left < -1000 {
        // Keep the intermediate value normal as long as possible by dividing in halves.
        result *= pow2(-500);
        left += 500;
    }
    let first = left / 2;
    result * pow2(first) * pow2(left - first)
}

impl BigInt {
    /// The integer 0.
    pub fn zero() -> Self {
        BigInt::default()
    }

    fn from_mag(negative: bool, mut mag: Vec<u32>) -> Self {
        trim(&mut mag);
        BigInt {
            negative: negative && !mag.is_empty(),
            mag,
        }
    }

    /// The integer of an unsigned machine word.
    pub fn from_u64(value: u64) -> Self {
        BigInt::from_mag(false, vec![value as u32, (value >> 32) as u32])
    }

    /// The integer of a signed machine word.
    pub fn from_i64(value: i64) -> Self {
        let magnitude = value.unsigned_abs();
        BigInt::from_mag(value < 0, vec![magnitude as u32, (magnitude >> 32) as u32])
    }

    /// Whether the integer is 0.
    pub fn is_zero(&self) -> bool {
        self.mag.is_empty()
    }

    /// Whether the integer is below 0.
    pub fn is_negative(&self) -> bool {
        self.negative
    }

    /// Whether the integer is odd.
    pub fn is_odd(&self) -> bool {
        self.mag.first().map_or(false, |limb| limb & 1 == 1)
    }

    /// The value when it fits 64 bits.
    pub fn to_i64(&self) -> Option<i64> {
        if self.mag.len() > 2 {
            return None;
        }
        let magnitude =
            self.mag.first().copied().unwrap_or(0) as u64 | (self.mag.get(1).copied().unwrap_or(0) as u64) << 32;
        if self.negative {
            if magnitude <= i64::MAX as u64 + 1 {
                Some((magnitude as i64).wrapping_neg())
            } else {
                None
            }
        } else {
            i64::try_from(magnitude).ok()
        }
    }

    /// `int.bit_length()`.
    pub fn bit_length(&self) -> u64 {
        mag_bit_length(&self.mag)
    }

    /// `-self`.
    pub fn neg(&self) -> Self {
        BigInt::from_mag(!self.negative, self.mag.clone())
    }

    /// `abs(self)`.
    pub fn abs(&self) -> Self {
        BigInt::from_mag(false, self.mag.clone())
    }

    /// `self + other`.
    pub fn add(&self, other: &BigInt) -> Self {
        if self.negative == other.negative {
            return BigInt::from_mag(self.negative, mag_add(&self.mag, &other.mag));
        }
        match mag_cmp(&self.mag, &other.mag) {
            Ordering::Equal => BigInt::zero(),
            Ordering::Greater => BigInt::from_mag(self.negative, mag_sub(&self.mag, &other.mag)),
            Ordering::Less => BigInt::from_mag(other.negative, mag_sub(&other.mag, &self.mag)),
        }
    }

    /// `self - other`.
    pub fn sub(&self, other: &BigInt) -> Self {
        self.add(&other.neg())
    }

    /// `self * other`.
    pub fn mul(&self, other: &BigInt) -> Self {
        BigInt::from_mag(self.negative != other.negative, mag_mul(&self.mag, &other.mag))
    }

    /// `divmod(self, other)`: the quotient rounded down, the remainder with the sign of the divisor.
    pub fn divmod(&self, other: &BigInt) -> Option<(BigInt, BigInt)> {
        if other.is_zero() {
            return None;
        }
        let (q, r) = mag_divrem(&self.mag, &other.mag);
        let mut quotient = BigInt::from_mag(self.negative != other.negative, q);
        let mut remainder = BigInt::from_mag(self.negative, r);
        if !remainder.is_zero() && remainder.negative != other.negative {
            quotient = quotient.sub(&BigInt::from_i64(1));
            remainder = remainder.add(other);
        }
        Some((quotient, remainder))
    }

    /// `self ** exponent`.
    pub fn pow(&self, mut exponent: u64) -> Self {
        let mut result = BigInt::from_i64(1);
        let mut base = self.clone();
        while exponent > 0 {
            if exponent & 1 == 1 {
                result = result.mul(&base);
            }
            exponent >>= 1;
            if exponent > 0 {
                base = base.mul(&base);
            }
        }
        result
    }

    /// The integer of ASCII digits in a radix from 2 to 36; None for a character that is no digit of it.
    pub fn parse_radix(digits: &[u8], radix: u32) -> Option<Self> {
        if digits.is_empty() {
            return None;
        }
        let mut values = Vec::with_capacity(digits.len());
        for digit in digits {
            values.push((*digit as char).to_digit(radix)?);
        }
        let mut mag: Vec<u32> = Vec::new();
        if radix.is_power_of_two() {
            let bits = radix.trailing_zeros();
            let mut acc = 0u64;
            let mut filled = 0u32;
            for value in values.iter().rev() {
                acc |= (*value as u64) << filled;
                filled += bits;
                if filled >= 32 {
                    mag.push(acc as u32);
                    acc >>= 32;
                    filled -= 32;
                }
            }
            if acc != 0 {
                mag.push(acc as u32);
            }
        } else {
            // Digits are taken in groups that fit one limb.
            let mut group_size = 0;
            let mut group_base = 1u64;
            while group_base * radix as u64 <= u32::MAX as u64 {
                group_base *= radix as u64;
                group_size += 1;
            }
            for chunk in values.chunks(group_size) {
                let mut value = 0u64;
                let mut base = 1u64;
                for digit in chunk {
                    value = value * radix as u64 + *digit as u64;
                    base *= radix as u64;
                }
                let mut carry = value;
                for limb in mag.iter_mut() {
                    let cur = *limb as u64 * base + carry;
                    *limb = cur as u32;
                    carry = cur >> 32;
                }
                if carry != 0 {
                    mag.push(carry as u32);
                }
            }
        }
        Some(BigInt::from_mag(false, mag))
    }

    /// Number of decimal digits of the magnitude; a zero has one.
    pub fn decimal_digits(&self) -> usize {
        let text = self.to_decimal_string();
        text.len() - usize::from(self.negative)
    }

    /// `str(self)`.
    pub fn to_decimal_string(&self) -> String {
        if self.mag.is_empty() {
            return "0".to_string();
        }
        let mut groups = Vec::new();
        let mut rest = self.mag.clone();
        while !rest.is_empty() {
            let (quotient, rem) = mag_divrem_small(&rest, 1_000_000_000);
            groups.push(rem);
            rest = quotient;
        }
        let mut out = String::with_capacity(groups.len() * 9 + 1);
        if self.negative {
            out.push('-');
        }
        let mut first = true;
        for group in groups.iter().rev() {
            if first {
                out.push_str(&group.to_string());
                first = false;
            } else {
                out.push_str(&format!("{group:09}"));
            }
        }
        out
    }

    /// The integer part of a float; None for an infinity or a NaN.
    pub fn from_f64(value: f64) -> Option<Self> {
        if !value.is_finite() {
            return None;
        }
        let bits = value.to_bits();
        let biased = ((bits >> 52) & 0x7ff) as i64;
        let fraction = bits & ((1u64 << 52) - 1);
        let (mantissa, exponent) = if biased == 0 {
            (fraction, -1074)
        } else {
            (fraction | (1u64 << 52), biased - 1075)
        };
        let magnitude = BigInt::from_u64(mantissa);
        let mag = if exponent >= 0 {
            mag_shl(&magnitude.mag, exponent as u64)
        } else {
            mag_shr(&magnitude.mag, (-exponent) as u64)
        };
        Some(BigInt::from_mag(value < 0.0, mag))
    }

    /// The nearest float, a tie going to the even one; None beyond the range of a float.
    pub fn to_f64(&self) -> Option<f64> {
        let bits = self.bit_length();
        if bits > 1024 {
            return None;
        }
        let value = if bits <= 64 {
            let low =
                self.mag.first().copied().unwrap_or(0) as u64 | (self.mag.get(1).copied().unwrap_or(0) as u64) << 32;
            low as f64
        } else {
            let shift = bits - 64;
            let top = mag_shr(&self.mag, shift);
            let mut top = top.first().copied().unwrap_or(0) as u64 | (top.get(1).copied().unwrap_or(0) as u64) << 32;
            if mag_low_bits_set(&self.mag, shift) {
                top |= 1;
            }
            ldexp(top as f64, shift as i64)
        };
        if value.is_infinite() {
            return None;
        }
        Some(if self.negative { -value } else { value })
    }

    /// The int as `x * 2**e` with `x` in [0.5, 1), rounded to the precision of a float, a tie to even; (0.0, 0)
    /// for zero.
    pub fn frexp(&self) -> (f64, i64) {
        let bits = self.bit_length();
        if bits == 0 {
            return (0.0, 0);
        }
        let mut exponent = bits as i64;
        let top = if bits <= 64 {
            let low =
                self.mag.first().copied().unwrap_or(0) as u64 | (self.mag.get(1).copied().unwrap_or(0) as u64) << 32;
            low << (64 - bits)
        } else {
            let shift = bits - 64;
            let top = mag_shr(&self.mag, shift);
            let mut top = top.first().copied().unwrap_or(0) as u64 | (top.get(1).copied().unwrap_or(0) as u64) << 32;
            if mag_low_bits_set(&self.mag, shift) {
                top |= 1;
            }
            top
        };
        // The conversion rounds the 64 leading bits to 53, a tie to even; the lowest bit holds the rest.
        let mut x = top as f64 / 18446744073709551616.0;
        if x == 1.0 {
            x = 0.5;
            exponent += 1;
        }
        (if self.negative { -x } else { x }, exponent)
    }

    /// `self / other` as Python divides two integers: the nearest float to the exact quotient.
    pub fn true_divide(&self, other: &BigInt) -> Result<f64, DivError> {
        if other.is_zero() {
            return Err(DivError::ZeroDivision);
        }
        let negate = self.negative != other.negative;
        let signed = |value: f64| if negate { -value } else { value };
        if self.is_zero() {
            return Ok(signed(0.0));
        }
        let a_bits = self.bit_length() as i64;
        let b_bits = other.bit_length() as i64;
        if a_bits <= 53 && b_bits <= 53 {
            let a = self.abs().to_f64().unwrap_or(0.0);
            let b = other.abs().to_f64().unwrap_or(1.0);
            return Ok(signed(a / b));
        }
        let diff = a_bits - b_bits;
        if diff > 1024 {
            return Err(DivError::Overflow);
        }
        if diff < -1021 - 53 - 1 {
            return Ok(signed(0.0));
        }
        let shift = diff.max(-1021) - 53 - 2;
        let mut inexact = false;
        let x = if shift <= 0 {
            mag_shl(&self.mag, (-shift) as u64)
        } else {
            inexact = mag_low_bits_set(&self.mag, shift as u64);
            mag_shr(&self.mag, shift as u64)
        };
        let (quotient, rem) = mag_divrem(&x, &other.mag);
        if !rem.is_empty() {
            inexact = true;
        }
        let x_bits = mag_bit_length(&quotient) as i64;
        let mut low =
            quotient.first().copied().unwrap_or(0) as u64 | (quotient.get(1).copied().unwrap_or(0) as u64) << 32;
        let extra_bits = x_bits.max(-1021 - shift) - 53;
        let mask = 1u64 << (extra_bits - 1);
        let probe = low | u64::from(inexact);
        if probe & mask != 0 && probe & (3 * mask - 1) != 0 {
            low += mask;
        }
        low &= !(2 * mask - 1);
        let dx = low as f64;
        if shift + x_bits >= 1024 && (shift + x_bits > 1024 || dx == ldexp(1.0, x_bits)) {
            return Err(DivError::Overflow);
        }
        Ok(signed(ldexp(dx, shift)))
    }

    /// `math.isqrt` of a value that is not negative.
    pub fn isqrt(&self) -> Self {
        if self.is_zero() {
            return BigInt::zero();
        }
        // Newton iteration from above.
        let bits = self.bit_length();
        let mut x = BigInt::from_mag(false, mag_shl(&[1], (bits + 1) / 2));
        loop {
            let (quotient, _) = mag_divrem(&self.mag, &x.mag);
            let sum = mag_add(&x.mag, &quotient);
            let next = BigInt::from_mag(false, mag_shr(&sum, 1));
            if mag_cmp(&next.mag, &x.mag) != Ordering::Less {
                return x;
            }
            x = next;
        }
    }

    /// `math.gcd` of two integers: never negative.
    pub fn gcd(&self, other: &BigInt) -> Self {
        let mut a = self.abs();
        let mut b = other.abs();
        while !b.is_zero() {
            let (_, rem) = mag_divrem(&a.mag, &b.mag);
            a = b;
            b = BigInt::from_mag(false, rem);
        }
        a
    }

    /// Comparison with a float by exact value; None for a NaN.
    pub fn cmp_f64(&self, value: f64) -> Option<Ordering> {
        if value.is_nan() {
            return None;
        }
        if value.is_infinite() {
            return Some(if value > 0.0 { Ordering::Less } else { Ordering::Greater });
        }
        let whole = BigInt::from_f64(value)?;
        match self.cmp(&whole) {
            Ordering::Equal => {
                let fraction = value - value.trunc();
                Some(if fraction > 0.0 {
                    Ordering::Less
                } else if fraction < 0.0 {
                    Ordering::Greater
                } else {
                    Ordering::Equal
                })
            }
            other => Some(other),
        }
    }
}

impl PartialOrd for BigInt {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for BigInt {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self.negative, other.negative) {
            (false, true) => Ordering::Greater,
            (true, false) => Ordering::Less,
            (false, false) => mag_cmp(&self.mag, &other.mag),
            (true, true) => mag_cmp(&other.mag, &self.mag),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn int(text: &str) -> BigInt {
        let (negative, digits) = match text.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, text),
        };
        let value = BigInt::parse_radix(digits.as_bytes(), 10).expect("digits");
        if negative {
            value.neg()
        } else {
            value
        }
    }

    #[test]
    fn arithmetic_matches_python() {
        let a = int("123456789012345678901234567890");
        let b = int("-987654321098765432109876543210");
        assert_eq!(a.add(&b).to_decimal_string(), "-864197532086419753208641975320");
        assert_eq!(a.sub(&b).to_decimal_string(), "1111111110111111111011111111100");
        assert_eq!(
            a.mul(&b).to_decimal_string(),
            "-121932631137021795226185032733622923332237463801111263526900"
        );
        let (q, r) = b.divmod(&int("1000000007")).expect("divisor");
        assert_eq!(q.to_decimal_string(), "-987654314185185232814");
        assert_eq!(r.to_decimal_string(), "420086488");
        let (q, r) = int("7").divmod(&int("-2")).expect("divisor");
        assert_eq!((q.to_i64(), r.to_i64()), (Some(-4), Some(-1)));
        let (q, r) = int("-7").divmod(&int("2")).expect("divisor");
        assert_eq!((q.to_i64(), r.to_i64()), (Some(-4), Some(1)));
        assert_eq!(int("2").pow(100).to_decimal_string(), "1267650600228229401496703205376");
        assert_eq!(int("2").pow(100).bit_length(), 101);
        assert_eq!(int("-3").pow(3).to_i64(), Some(-27));
        assert!(int("5").divmod(&BigInt::zero()).is_none());
    }

    #[test]
    fn long_division_matches_python() {
        let a = int("340282366920938463463374607431768211455340282366920938463463374607431768211455");
        let b = int("18446744073709551615000000000000000001");
        let (q, r) = a.divmod(&b).expect("divisor");
        assert_eq!(q.to_decimal_string(), "18446744073709551616999999999999999999018");
        assert_eq!(r.to_decimal_string(), "8240973594166532393374607431768212437");
        assert_eq!(a.isqrt().to_decimal_string(), "583337266871351588485794611204430281837");
        let c = int("1157920892373161954235709850086879078532699846656405640394575840079131296399360");
        assert_eq!(a.gcd(&c).to_i64(), Some(5));
    }

    #[test]
    fn floats_round_as_python_rounds() {
        assert_eq!(int("9007199254740993").to_f64(), Some(9007199254740992.0));
        assert_eq!(int("9007199254740995").to_f64(), Some(9007199254740996.0));
        assert_eq!(int("2").pow(1023).to_f64(), Some(8.98846567431158e307));
        assert_eq!(int("2").pow(1024).to_f64(), None);
        assert_eq!(
            BigInt::from_f64(1e22).map(|v| v.to_decimal_string()),
            Some("10000000000000000000000".to_string())
        );
        assert_eq!(BigInt::from_f64(-2.9).and_then(|v| v.to_i64()), Some(-2));
        assert_eq!(int("1").true_divide(&int("3")), Ok(1.0 / 3.0));
        assert_eq!(int("10").pow(400).true_divide(&int("10").pow(399)), Ok(10.0));
        assert_eq!(int("1").true_divide(&int("10").pow(400)), Ok(0.0));
        assert_eq!(int("10").pow(400).true_divide(&int("7")), Err(DivError::Overflow));
        assert_eq!(int("1").true_divide(&int("10").pow(320)), Ok(1e-320));
        assert_eq!(
            BigInt::zero().true_divide(&int("-5")).map(f64::to_bits),
            Ok((-0.0f64).to_bits())
        );
        assert_eq!(
            int("9007199254740993").cmp_f64(9007199254740992.0),
            Some(Ordering::Greater)
        );
        assert_eq!(int("1").cmp_f64(1.5), Some(Ordering::Less));
        assert_eq!(int("-1").cmp_f64(-1.5), Some(Ordering::Greater));
    }
}
