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

//! Launch substitutions that design values carry.

use std::sync::OnceLock;

use regex::Regex;

/// A launch variable reference, capturing its name: `VAR_PATTERN` of the design format.
///
/// Whitespace is what Python's `\s` matches: the Unicode white space and the separators U+001C to U+001F.
pub fn var_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| Regex::new(r"\$\(var[\s\x1c-\x1f]+([^()$\s\x1c-\x1f]+)[\s\x1c-\x1f]*\)").expect("pattern"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variable_references_are_found_with_their_names() {
        let names: Vec<&str> = var_pattern()
            .captures_iter("$(var a)/$(var  b_1 ) $(var) $(var c d) $(var $(var e))")
            .map(|c| c.get(1).map_or("", |m| m.as_str()))
            .collect();
        assert_eq!(names, ["a", "b_1", "e"]);
        assert!(var_pattern().is_match("$(var\u{1f}x)"));
    }
}
