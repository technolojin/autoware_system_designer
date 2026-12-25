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

//! The character class the `repr` of a string asks the Unicode database for.

use super::unicode_tables::PRINTABLE;

/// `str.isprintable` of one character.
pub(super) fn is_printable(c: char) -> bool {
    if c.is_ascii() {
        return (' '..='~').contains(&c);
    }
    let code = c as u32;
    let index = PRINTABLE.partition_point(|(_, end)| *end < code);
    PRINTABLE.get(index).map_or(false, |(start, _)| *start <= code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn printable_matches_python() {
        assert!(is_printable('é') && !is_printable('\u{a0}') && !is_printable('\u{200b}') && !is_printable('\u{7f}'));
    }
}
