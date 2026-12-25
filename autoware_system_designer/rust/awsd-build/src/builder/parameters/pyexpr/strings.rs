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

//! Value of a string or bytes literal: prefixes, quotes and escape sequences as the Python parser reads them.

use super::ast::Constant;

/// Why a literal has no value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum StringError {
    /// `str(UnicodeDecodeError)` of the escape decoder.
    Unicode(String),
    /// `str(ValueError)` of the bytes escape decoder.
    Value(String),
    /// A syntax error at the literal.
    Syntax(String),
    /// A literal Python reads and this reader does not.
    Unsupported(String),
}

fn hex_value(byte: u8) -> Option<u32> {
    (byte as char).to_digit(16)
}

fn unicode_error(start: usize, end: usize, bytes: &[u8], reason: &str) -> StringError {
    if end == start + 1 {
        StringError::Unicode(format!(
            "'unicodeescape' codec can't decode byte 0x{:02x} in position {start}: {reason}",
            bytes.get(start).copied().unwrap_or(0)
        ))
    } else {
        StringError::Unicode(format!(
            "'unicodeescape' codec can't decode bytes in position {start}-{}: {reason}",
            end.saturating_sub(1)
        ))
    }
}

/// Text of a literal body with escape sequences.
///
/// As the Python parser does, the body is first rewritten so that every character beyond ASCII is an escape
/// of ten bytes; the positions in an error message count the bytes of that rewritten text.
pub(super) fn decode_unicode_with_escapes(text: &str) -> Result<String, StringError> {
    let source = text.as_bytes();
    let mut buf: Vec<u8> = Vec::with_capacity(source.len() + 16);
    let mut index = 0;
    while index < source.len() {
        if source[index] == b'\\' {
            buf.push(b'\\');
            index += 1;
            if index >= source.len() || source[index] & 0x80 != 0 {
                buf.extend_from_slice(b"u005c");
                if index >= source.len() {
                    break;
                }
            }
        }
        if source[index] & 0x80 != 0 {
            let start = index;
            while index < source.len() && source[index] & 0x80 != 0 {
                index += 1;
            }
            for c in text[start..index].chars() {
                buf.extend_from_slice(format!("\\U{:08x}", c as u32).as_bytes());
            }
        } else {
            buf.push(source[index]);
            index += 1;
        }
    }

    let mut out = String::with_capacity(buf.len());
    let end = buf.len();
    let mut s = 0;
    while s < end {
        let c = buf[s];
        if c != b'\\' {
            out.push(c as char);
            s += 1;
            continue;
        }
        let start = s;
        s += 1;
        if s >= end {
            return Err(unicode_error(start, s, &buf, "\\ at end of string"));
        }
        let c = buf[s];
        s += 1;
        let (count, message) = match c {
            b'\n' => continue,
            b'\\' => {
                out.push('\\');
                continue;
            }
            b'\'' => {
                out.push('\'');
                continue;
            }
            b'"' => {
                out.push('"');
                continue;
            }
            b'b' => {
                out.push('\u{8}');
                continue;
            }
            b'f' => {
                out.push('\u{c}');
                continue;
            }
            b't' => {
                out.push('\t');
                continue;
            }
            b'n' => {
                out.push('\n');
                continue;
            }
            b'r' => {
                out.push('\r');
                continue;
            }
            b'v' => {
                out.push('\u{b}');
                continue;
            }
            b'a' => {
                out.push('\u{7}');
                continue;
            }
            b'0'..=b'7' => {
                let mut value = (c - b'0') as u32;
                if s < end && (b'0'..=b'7').contains(&buf[s]) {
                    value = (value << 3) + (buf[s] - b'0') as u32;
                    s += 1;
                    if s < end && (b'0'..=b'7').contains(&buf[s]) {
                        value = (value << 3) + (buf[s] - b'0') as u32;
                        s += 1;
                    }
                }
                out.push(char::from_u32(value).unwrap_or('\u{0}'));
                continue;
            }
            b'x' => (2, "truncated \\xXX escape"),
            b'u' => (4, "truncated \\uXXXX escape"),
            b'U' => (8, "truncated \\UXXXXXXXX escape"),
            b'N' => {
                let message = "malformed \\N character escape";
                if s >= end {
                    return Err(unicode_error(start, s, &buf, message));
                }
                if buf[s] == b'{' {
                    s += 1;
                    let name_start = s;
                    while s < end && buf[s] != b'}' {
                        s += 1;
                    }
                    if s >= end {
                        return Err(unicode_error(start, s, &buf, message));
                    }
                    if s > name_start {
                        return Err(StringError::Unsupported(
                            "a \\N{...} character name escape is not supported".to_string(),
                        ));
                    }
                }
                return Err(unicode_error(start, s, &buf, message));
            }
            other => {
                out.push('\\');
                out.push(other as char);
                continue;
            }
        };
        let mut value = 0u32;
        for _ in 0..count {
            if s >= end {
                return Err(unicode_error(start, s, &buf, message));
            }
            match hex_value(buf[s]) {
                Some(digit) => value = (value << 4) | digit,
                None => return Err(unicode_error(start, s, &buf, message)),
            }
            s += 1;
        }
        if value > 0x10ffff {
            return Err(unicode_error(start, s, &buf, "illegal Unicode character"));
        }
        match char::from_u32(value) {
            Some(ch) => out.push(ch),
            None => {
                return Err(StringError::Unsupported(format!(
                    "a string holding the surrogate U+{value:04X} is not supported"
                )))
            }
        }
    }
    Ok(out)
}

/// Bytes of a bytes literal body with escape sequences.
pub(super) fn decode_bytes_with_escapes(source: &[u8]) -> Result<Vec<u8>, StringError> {
    let mut out = Vec::with_capacity(source.len());
    let end = source.len();
    let mut s = 0;
    while s < end {
        if source[s] != b'\\' {
            out.push(source[s]);
            s += 1;
            continue;
        }
        s += 1;
        if s == end {
            return Err(StringError::Value("Trailing \\ in string".to_string()));
        }
        let c = source[s];
        s += 1;
        match c {
            b'\n' => {}
            b'\\' => out.push(b'\\'),
            b'\'' => out.push(b'\''),
            b'"' => out.push(b'"'),
            b'b' => out.push(8),
            b'f' => out.push(12),
            b't' => out.push(b'\t'),
            b'n' => out.push(b'\n'),
            b'r' => out.push(b'\r'),
            b'v' => out.push(11),
            b'a' => out.push(7),
            b'0'..=b'7' => {
                let mut value = (c - b'0') as u32;
                if s < end && (b'0'..=b'7').contains(&source[s]) {
                    value = (value << 3) + (source[s] - b'0') as u32;
                    s += 1;
                    if s < end && (b'0'..=b'7').contains(&source[s]) {
                        value = (value << 3) + (source[s] - b'0') as u32;
                        s += 1;
                    }
                }
                out.push(value as u8);
            }
            b'x' => {
                let digits = if s + 1 < end {
                    hex_value(source[s]).zip(hex_value(source[s + 1]))
                } else {
                    None
                };
                match digits {
                    Some((high, low)) => {
                        out.push(((high << 4) + low) as u8);
                        s += 2;
                    }
                    None => return Err(StringError::Value(format!("invalid \\x escape at position {}", s - 2))),
                }
            }
            _ => {
                out.push(b'\\');
                s -= 1;
            }
        }
    }
    Ok(out)
}

/// Decodes the text of a string literal that is no f-string: with or without escapes.
pub(super) fn decode_string(raw: bool, text: &str) -> Result<String, StringError> {
    if raw {
        Ok(text.to_string())
    } else {
        decode_unicode_with_escapes(text)
    }
}

/// Value of a STRING token: its text holds the prefix letters and the quotes.
pub(super) fn parse_string(token: &str) -> Result<Constant, StringError> {
    let bytes = token.as_bytes();
    let mut index = 0;
    let mut bytesmode = false;
    let mut rawmode = false;
    while index < bytes.len() && (!bytesmode || !rawmode) {
        match bytes[index] {
            b'b' | b'B' => {
                bytesmode = true;
                index += 1;
            }
            b'u' | b'U' => index += 1,
            b'r' | b'R' => {
                rawmode = true;
                index += 1;
            }
            _ => break,
        }
    }
    let internal = || StringError::Syntax("bad string literal".to_string());
    let quote = *bytes.get(index).ok_or_else(internal)?;
    if quote != b'\'' && quote != b'"' {
        return Err(internal());
    }
    let mut body = &token[index + 1..];
    if body.as_bytes().last() != Some(&quote) {
        return Err(internal());
    }
    body = &body[..body.len() - 1];
    let raw_body = body.as_bytes();
    if raw_body.len() >= 4 && raw_body[0] == quote && raw_body[1] == quote {
        if raw_body[raw_body.len() - 1] != quote || raw_body[raw_body.len() - 2] != quote {
            return Err(internal());
        }
        body = &body[2..body.len() - 2];
    }
    let rawmode = rawmode || !body.contains('\\');
    if bytesmode {
        if !body.is_ascii() {
            return Err(StringError::Syntax(
                "bytes can only contain ASCII literal characters".to_string(),
            ));
        }
        if rawmode {
            return Ok(Constant::Bytes(body.as_bytes().to_vec()));
        }
        return decode_bytes_with_escapes(body.as_bytes()).map(Constant::Bytes);
    }
    decode_string(rawmode, body).map(Constant::Str)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literals_have_the_value_python_reads() {
        assert_eq!(
            parse_string("'a\\x41\\u00e9\\101\\n'"),
            Ok(Constant::Str("aAéA\n".to_string()))
        );
        assert_eq!(parse_string("r'a\\d'"), Ok(Constant::Str("a\\d".to_string())));
        assert_eq!(parse_string("'a\\d'"), Ok(Constant::Str("a\\d".to_string())));
        assert_eq!(parse_string("'''a'b'''"), Ok(Constant::Str("a'b".to_string())));
        assert_eq!(parse_string("''"), Ok(Constant::Str(String::new())));
        assert_eq!(parse_string("Rb'\\x00'"), Ok(Constant::Bytes(b"\\x00".to_vec())));
        assert_eq!(
            parse_string("b'\\xff\\777\\q'"),
            Ok(Constant::Bytes(vec![0xff, 0xff, b'\\', b'q']))
        );
        assert_eq!(
            parse_string("'\\xZZ'"),
            Err(StringError::Unicode(
                "'unicodeescape' codec can't decode bytes in position 0-1: truncated \\xXX escape".to_string()
            ))
        );
        assert_eq!(
            parse_string("'é\\u12'"),
            Err(StringError::Unicode(
                "'unicodeescape' codec can't decode bytes in position 10-13: truncated \\uXXXX escape".to_string()
            ))
        );
        assert_eq!(
            parse_string("b'a\\xZ'"),
            Err(StringError::Value("invalid \\x escape at position 1".to_string()))
        );
    }
}
