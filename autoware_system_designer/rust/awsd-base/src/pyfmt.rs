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

//! Text forms that Python gives to numbers and strings.
//!
//! Generated files and messages hold values the Python builder wrote with `repr`, `str` and `json.dumps`; the
//! functions here write the same text.

/// `repr(x)` of a float: the shortest digits that read back as `x`, in exponent form below 1e-4 and from 1e16.
pub fn float_repr(x: f64) -> String {
    if x.is_nan() {
        return "nan".to_string();
    }
    if x.is_infinite() {
        return if x > 0.0 { "inf" } else { "-inf" }.to_string();
    }
    if x == 0.0 {
        return if x.is_sign_negative() { "-0.0" } else { "0.0" }.to_string();
    }
    // `{:e}` writes the shortest digits that round-trip, as `d.ddde<exp>`.
    let scientific = format!("{:e}", x.abs());
    let (mantissa, exponent) = scientific.split_once('e').expect("exponent form");
    let exponent: i32 = exponent.parse().expect("exponent");
    let mut digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    if let Some(even) = tie_to_even(x.abs(), &digits, exponent) {
        digits = even;
    }
    let mut out = String::new();
    if x < 0.0 {
        out.push('-');
    }
    if (-4..16).contains(&exponent) {
        if exponent >= 0 {
            let integer_digits = exponent as usize + 1;
            if digits.len() <= integer_digits {
                out.push_str(&digits);
                out.push_str(&"0".repeat(integer_digits - digits.len()));
                out.push_str(".0");
            } else {
                out.push_str(&digits[..integer_digits]);
                out.push('.');
                out.push_str(&digits[integer_digits..]);
            }
        } else {
            out.push_str("0.");
            out.push_str(&"0".repeat((-exponent - 1) as usize));
            out.push_str(&digits);
        }
    } else {
        out.push_str(&digits[..1]);
        if digits.len() > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        out.push(if exponent < 0 { '-' } else { '+' });
        out.push_str(&format!("{:02}", exponent.abs()));
    }
    out
}

/// Digits of `repr` where two texts of the shortest length are equally near to the float: Python takes the one
/// whose last digit is even, while `{:e}` may take the other. None where the shortest text is the only nearest.
fn tie_to_even(x: f64, digits: &str, exponent: i32) -> Option<String> {
    let bits = x.to_bits();
    let (mantissa, binary_exponent) = match ((bits >> 52) & 0x7ff) as i32 {
        0 => (bits & ((1 << 52) - 1), -1074),
        biased => ((bits & ((1 << 52) - 1)) | (1 << 52), biased - 1075),
    };
    // The decimal text of a float ends: it has as many digits after the point as the float has bits there.
    let places = -(binary_exponent + mantissa.trailing_zeros() as i32);
    if places < 1 || places != digits.len() as i32 - exponent {
        return None;
    }
    // One digit more than the shortest text, and that digit is a 5: the float is halfway between two texts.
    let exact: String = format!("{x:.*}", places as usize)
        .chars()
        .filter(|c| *c != '.')
        .collect();
    let exact = exact.trim_start_matches('0');
    if exact.len() != digits.len() + 1 {
        return None;
    }
    let below = &exact[..digits.len()];
    let last = below.as_bytes()[below.len() - 1];
    let even = match last {
        b'9' => return None,
        last if (last - b'0') % 2 == 0 => below.to_string(),
        last => format!("{}{}", &below[..below.len() - 1], (last + 1) as char),
    };
    // Below a power of two the floats lie twice as close, so the text below it may read back as another float.
    let reads_back = format!("{}.{}e{exponent}", &even[..1], &even[1..]).parse() == Ok(x);
    reads_back.then_some(even)
}

/// True for a character `repr` writes as an escape though it is no control character below U+0080.
fn is_unprintable(c: char) -> bool {
    let code = c as u32;
    matches!(
        code,
        0x7f..=0xa0
            | 0xad
            | 0x1680
            | 0x2000..=0x200f
            | 0x2028..=0x202f
            | 0x205f..=0x2064
            | 0x3000
            | 0xfeff
            | 0xfff9..=0xfffb
            | 0xe000..=0xf8ff
    )
}

/// `repr(s)` of a str: single quotes unless it holds one and no double quote.
///
/// Python decides what is printable from the Unicode database; here the separators and the format characters
/// in common use are escaped, which covers what a design file holds.
pub fn str_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || is_unprintable(c) => {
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

/// `repr` of a list of strings: `['a', 'b']`.
pub fn str_list_repr<S: AsRef<str>>(items: &[S]) -> String {
    let parts: Vec<String> = items.iter().map(|s| str_repr(s.as_ref())).collect();
    format!("[{}]", parts.join(", "))
}

/// `repr` of a tuple of strings: `('a', 'b')`, with the comma a tuple of one takes.
pub fn str_tuple_repr<S: AsRef<str>>(items: &[S]) -> String {
    let parts: Vec<String> = items.iter().map(|s| str_repr(s.as_ref())).collect();
    if parts.len() == 1 {
        format!("({},)", parts[0])
    } else {
        format!("({})", parts.join(", "))
    }
}

/// True for a character `str.isspace` holds for: the Unicode white space and the separators U+001C to U+001F.
pub fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// `text.strip()`: without the white space at both ends.
pub fn strip(text: &str) -> &str {
    text.trim_matches(is_space)
}

/// First code point of each run of ten decimal digits (Unicode 15.0, category Nd), in ascending order.
const DECIMAL_ZEROS: [u32; 68] = [
    0x30, 0x660, 0x6f0, 0x7c0, 0x966, 0x9e6, 0xa66, 0xae6, 0xb66, 0xbe6, 0xc66, 0xce6, 0xd66, 0xde6, 0xe50, 0xed0,
    0xf20, 0x1040, 0x1090, 0x17e0, 0x1810, 0x1946, 0x19d0, 0x1a80, 0x1a90, 0x1b50, 0x1bb0, 0x1c40, 0x1c50, 0xa620,
    0xa8d0, 0xa900, 0xa9d0, 0xa9f0, 0xaa50, 0xabf0, 0xff10, 0x104a0, 0x10d30, 0x11066, 0x110f0, 0x11136, 0x111d0,
    0x112f0, 0x11450, 0x114d0, 0x11650, 0x116c0, 0x11730, 0x118e0, 0x11950, 0x11c50, 0x11d50, 0x11da0, 0x11f50,
    0x16a60, 0x16ac0, 0x16b50, 0x1d7ce, 0x1d7d8, 0x1d7e2, 0x1d7ec, 0x1d7f6, 0x1e140, 0x1e2f0, 0x1e4f0, 0x1e950,
    0x1fbf0,
];

/// Value of a decimal digit of any script, as `int`, `float` and `Decimal` read one; None for any other character.
pub fn decimal_digit(c: char) -> Option<u32> {
    let code = c as u32;
    let run = DECIMAL_ZEROS.partition_point(|zero| *zero <= code).checked_sub(1)?;
    Some(code - DECIMAL_ZEROS[run]).filter(|digit| *digit < 10)
}

/// `float(text)`: decimal and exponent forms, `inf`, `nan`, underscores between digits, digits of any script.
///
/// The white space around the number is the Unicode one: unlike `str.strip`, `float` keeps U+001C to U+001F.
pub fn parse_float(text: &str) -> Option<f64> {
    let lowered: String = text
        .trim()
        .chars()
        .map(|c| {
            decimal_digit(c)
                .and_then(|digit| char::from_digit(digit, 10))
                .unwrap_or(c.to_ascii_lowercase())
        })
        .collect();
    let (sign, body) = match lowered.strip_prefix('-') {
        Some(rest) => (-1.0, rest),
        None => (1.0, lowered.strip_prefix('+').unwrap_or(&lowered)),
    };
    match body {
        "inf" | "infinity" => return Some(sign * f64::INFINITY),
        "nan" => return Some(f64::NAN),
        _ => {}
    }
    // A number has one sign.
    if body.starts_with(['+', '-']) {
        return None;
    }
    if body.is_empty()
        || !body
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | 'e' | '+' | '-' | '_'))
    {
        return None;
    }
    // An underscore stands between two digits only.
    let bytes = body.as_bytes();
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b'_' {
            let before = index.checked_sub(1).map(|i| bytes[i]);
            let after = bytes.get(index + 1).copied();
            if !matches!((before, after), (Some(b), Some(a)) if b.is_ascii_digit() && a.is_ascii_digit()) {
                return None;
            }
        }
    }
    let cleaned: String = body.chars().filter(|c| *c != '_').collect();
    if !cleaned.chars().any(|c| c.is_ascii_digit()) {
        return None;
    }
    cleaned.parse::<f64>().ok().map(|value| sign * value)
}

/// `int(text)` for a decimal integer, with surrounding whitespace, a sign and underscores between digits.
pub fn parse_int(text: &str) -> Option<i64> {
    let trimmed = text.trim();
    let (negative, body) = match trimmed.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, trimmed.strip_prefix('+').unwrap_or(trimmed)),
    };
    if body.is_empty() || body.starts_with('_') || body.ends_with('_') || body.contains("__") {
        return None;
    }
    if !body.chars().all(|c| c.is_ascii_digit() || c == '_') {
        return None;
    }
    let cleaned: String = body.chars().filter(|c| *c != '_').collect();
    let magnitude: i128 = cleaned.parse().ok()?;
    i64::try_from(if negative { -magnitude } else { magnitude }).ok()
}

/// `round(x)` of a float to an integer: a tie goes to the even neighbour.
pub fn round_half_even(x: f64) -> i64 {
    let rounded = x.round();
    if (x - x.trunc()).abs() == 0.5 && rounded % 2.0 != 0.0 {
        (rounded - x.signum()) as i64
    } else {
        rounded as i64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn float_repr_matches_python() {
        for (value, text) in [
            (1.0, "1.0"),
            (0.1, "0.1"),
            (-2.5, "-2.5"),
            (100.0, "100.0"),
            (1e15, "1000000000000000.0"),
            (1e16, "1e+16"),
            (1.5e16, "1.5e+16"),
            (1.2345e22, "1.2345e+22"),
            (0.0001, "0.0001"),
            (0.00001, "1e-05"),
            (1.5e-7, "1.5e-07"),
            (123456.789, "123456.789"),
            (1e100, "1e+100"),
            (5e-324, "5e-324"),
            (0.30000000000000004, "0.30000000000000004"),
            // Halfway between two texts of the shortest length: the one whose last digit is even.
            (1403207743408419.0 + 0.25, "1403207743408419.2"),
            (1403207743408419.0 + 0.75, "1403207743408419.8"),
            (-1125899906842624.0 - 0.25, "-1125899906842624.2"),
            (562949953421312.0 + 0.25, "562949953421312.2"),
            (140737488355328.0 + 0.125, "140737488355328.12"),
            (140737488355328.0 + 0.375, "140737488355328.38"),
            // Halfway too, but the even text below this power of two reads back as the float before it.
            (1.0 / 16_777_216.0, "5.960464477539063e-08"),
        ] {
            assert_eq!(float_repr(value), text);
        }
        assert_eq!(float_repr(f64::INFINITY), "inf");
        assert_eq!(float_repr(-0.0), "-0.0");
    }

    #[test]
    fn str_repr_matches_python() {
        assert_eq!(str_repr("abc"), "'abc'");
        assert_eq!(str_repr("it's"), "\"it's\"");
        assert_eq!(str_repr("a'b\"c"), "'a\\'b\"c'");
        assert_eq!(str_repr("a\nb\\"), "'a\\nb\\\\'");
        assert_eq!(str_repr("\x01é日"), "'\\x01é日'");
        assert_eq!(str_list_repr(&["a", "b"]), "['a', 'b']");
        assert_eq!(str_tuple_repr(&["a"]), "('a',)");
    }

    #[test]
    fn number_parsing_matches_python() {
        assert_eq!(parse_float(" 1e3 "), Some(1000.0));
        assert_eq!(parse_float("1_000.5"), Some(1000.5));
        assert_eq!(parse_float("-inf"), Some(f64::NEG_INFINITY));
        assert_eq!(parse_float("1e"), None);
        assert_eq!(parse_float("0x10"), None);
        assert_eq!(parse_float("+-1"), None);
        assert_eq!(parse_float("--1"), None);
        assert_eq!(parse_float("\u{a0}\u{ff11}\u{662}.5\u{3000}"), Some(12.5));
        assert_eq!(parse_float("\u{1f}1"), None);
        assert_eq!(parse_int("+12"), Some(12));
        assert_eq!(parse_int("1_0"), Some(10));
        assert_eq!(parse_int("1.0"), None);
        assert_eq!(round_half_even(0.5), 0);
        assert_eq!(round_half_even(1.5), 2);
        assert_eq!(round_half_even(2.5), 2);
        assert_eq!(round_half_even(-0.5), 0);
        assert_eq!(round_half_even(2.6), 3);
    }

    #[test]
    fn white_space_and_digits_match_python() {
        assert_eq!(strip(" \t\u{1f}a b\u{3000}\n"), "a b");
        assert_eq!(strip("\u{200b}a"), "\u{200b}a");
        assert_eq!(decimal_digit('7'), Some(7));
        assert_eq!(decimal_digit('\u{663}'), Some(3));
        assert_eq!(decimal_digit('\u{ff19}'), Some(9));
        assert_eq!(decimal_digit('a'), None);
        assert_eq!(decimal_digit('\u{b2}'), None);
        assert_eq!(decimal_digit('\u{66a}'), None);
    }
}
