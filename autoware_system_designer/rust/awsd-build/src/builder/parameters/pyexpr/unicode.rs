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

//! Character classes Python asks the Unicode database for: identifiers, printable characters, NFKC forms.

use super::unicode_tables::{NFKC_ASCII_RUNS, NFKC_ASCII_TEXTS, PRINTABLE, XID_CONTINUE, XID_START};

fn in_ranges(ranges: &[(u32, u32)], code: u32) -> bool {
    let index = ranges.partition_point(|(_, end)| *end < code);
    ranges.get(index).map_or(false, |(start, _)| *start <= code)
}

/// Whether a character starts an identifier.
pub(super) fn is_xid_start(c: char) -> bool {
    if c.is_ascii() {
        c.is_ascii_alphabetic() || c == '_'
    } else {
        in_ranges(&XID_START, c as u32)
    }
}

/// Whether a character continues an identifier.
pub(super) fn is_xid_continue(c: char) -> bool {
    if c.is_ascii() {
        c.is_ascii_alphanumeric() || c == '_'
    } else {
        in_ranges(&XID_CONTINUE, c as u32)
    }
}

/// `str.isprintable` of one character.
pub(super) fn is_printable(c: char) -> bool {
    if c.is_ascii() {
        (' '..='~').contains(&c)
    } else {
        in_ranges(&PRINTABLE, c as u32)
    }
}

/// An identifier as the parser keeps it: each character whose NFKC form is ASCII in that form.
///
/// Python normalizes the whole name to NFKC. The characters covered here are those that can turn a name into
/// one the evaluator knows; any other character is kept as written.
pub(super) fn normalize_identifier(name: &str) -> String {
    if name.is_ascii() {
        return name.to_string();
    }
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        let code = c as u32;
        if c.is_ascii() {
            out.push(c);
            continue;
        }
        let run = NFKC_ASCII_RUNS.partition_point(|(start, _, _)| *start <= code);
        if let Some((start, length, ascii)) = run.checked_sub(1).map(|index| NFKC_ASCII_RUNS[index]) {
            if code < start + length {
                out.push((ascii + (code - start) as u8) as char);
                continue;
            }
        }
        match NFKC_ASCII_TEXTS.binary_search_by_key(&code, |(key, _)| *key) {
            Ok(index) => out.push_str(NFKC_ASCII_TEXTS[index].1),
            Err(_) => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes_match_python() {
        assert!(is_xid_start('é') && is_xid_start('日') && !is_xid_start('€') && !is_xid_start('1'));
        assert!(is_xid_continue('\u{301}') && !is_xid_start('\u{301}'));
        assert!(is_printable('é') && !is_printable('\u{a0}') && !is_printable('\u{200b}') && !is_printable('\u{7f}'));
        assert_eq!(normalize_identifier("ｓｉｎ"), "sin");
        assert_eq!(normalize_identifier("𝐦𝐚𝐱"), "max");
        assert_eq!(normalize_identifier("ﬁ"), "fi");
        assert_eq!(normalize_identifier("é"), "é");
    }
}
