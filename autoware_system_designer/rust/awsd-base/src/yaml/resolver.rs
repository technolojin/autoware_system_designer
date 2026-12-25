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

//! Type a plain scalar takes, as PyYAML's resolver decides it from the text.
//!
//! PyYAML keeps a list of patterns per first character and takes the first that matches; the lists below hold
//! the patterns of its `Resolver` in the order it adds them.

use std::sync::OnceLock;

use regex::Regex;

/// Tag of a scalar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScalarTag {
    Null,
    Bool,
    Int,
    Float,
    Str,
    /// `<<`: the key that merges mappings into the one holding it.
    Merge,
    /// A date or a date with a time; kept as text, as `Value` has no date.
    Timestamp,
    /// `=`: PyYAML resolves it and has no value for it.
    Value,
    /// `!`, `&` or `*`: PyYAML resolves these and has no value for them.
    Yaml,
}

impl ScalarTag {
    /// Tag as a document writes it in short form.
    pub(crate) fn short_name(self) -> &'static str {
        match self {
            ScalarTag::Null => "!!null",
            ScalarTag::Bool => "!!bool",
            ScalarTag::Int => "!!int",
            ScalarTag::Float => "!!float",
            ScalarTag::Str => "!!str",
            ScalarTag::Merge => "!!merge",
            ScalarTag::Timestamp => "!!timestamp",
            ScalarTag::Value => "!!value",
            ScalarTag::Yaml => "!!yaml",
        }
    }
}

macro_rules! pattern {
    ($name:ident, $text:expr) => {
        fn $name() -> &'static Regex {
            static PATTERN: OnceLock<Regex> = OnceLock::new();
            PATTERN.get_or_init(|| Regex::new($text).expect("pattern"))
        }
    };
}

pattern!(
    bool_pattern,
    r"^(?:yes|Yes|YES|no|No|NO|true|True|TRUE|false|False|FALSE|on|On|ON|off|Off|OFF)$"
);
pattern!(
    float_pattern,
    concat!(
        r"^(?:[-+]?(?:[0-9][0-9_]*)\.[0-9_]*(?:[eE][-+][0-9]+)?",
        r"|\.[0-9][0-9_]*(?:[eE][-+][0-9]+)?",
        r"|[-+]?[0-9][0-9_]*(?::[0-5]?[0-9])+\.[0-9_]*",
        r"|[-+]?\.(?:inf|Inf|INF)",
        r"|\.(?:nan|NaN|NAN))$"
    )
);
pattern!(
    int_pattern,
    concat!(
        r"^(?:[-+]?0b[0-1_]+",
        r"|[-+]?0[0-7_]+",
        r"|[-+]?(?:0|[1-9][0-9_]*)",
        r"|[-+]?0x[0-9a-fA-F_]+",
        r"|[-+]?[1-9][0-9_]*(?::[0-5]?[0-9])+)$"
    )
);
pattern!(null_pattern, r"^(?:~|null|Null|NULL|)$");
pattern!(
    timestamp_pattern,
    concat!(
        r"^(?:[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]",
        r"|[0-9][0-9][0-9][0-9]-[0-9][0-9]?-[0-9][0-9]?(?:[Tt]|[ \t]+)[0-9][0-9]?",
        r":[0-9][0-9]:[0-9][0-9](?:\.[0-9]*)?",
        r"(?:[ \t]*(?:Z|[-+][0-9][0-9]?(?::[0-9][0-9])?))?)$"
    )
);
// A float in exponent notation, with the forms YAML 1.1 reads as a string (1e-3, 1.5e3); a design file reads
// them as rcl and YAML 1.2 do.
pattern!(
    exponent_float_pattern,
    r"^[-+]?(?:[0-9]+\.?[0-9]*|\.[0-9]+)[eE][-+]?[0-9]+$"
);

/// Tag of a plain scalar. `exponent_float` adds the pattern of the design file loader, tried last.
pub(crate) fn resolve_plain(value: &str, exponent_float: bool) -> ScalarTag {
    let Some(first) = value.chars().next() else {
        return ScalarTag::Null;
    };
    let exponent = || exponent_float && exponent_float_pattern().is_match(value);
    match first {
        'y' | 'Y' | 't' | 'T' | 'f' | 'F' | 'o' | 'O' if bool_pattern().is_match(value) => ScalarTag::Bool,
        'n' | 'N' if bool_pattern().is_match(value) => ScalarTag::Bool,
        'n' | 'N' | '~' if null_pattern().is_match(value) => ScalarTag::Null,
        '0'..='9' | '-' | '+' | '.' if float_pattern().is_match(value) => ScalarTag::Float,
        '0'..='9' | '-' | '+' if int_pattern().is_match(value) => ScalarTag::Int,
        '0'..='9' if timestamp_pattern().is_match(value) => ScalarTag::Timestamp,
        '0'..='9' | '-' | '+' | '.' if exponent() => ScalarTag::Float,
        '<' if value == "<<" => ScalarTag::Merge,
        '=' if value == "=" => ScalarTag::Value,
        '!' | '&' | '*' if value.len() == 1 => ScalarTag::Yaml,
        _ => ScalarTag::Str,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_scalars_resolve_as_in_pyyaml() {
        for (text, tag) in [
            ("", ScalarTag::Null),
            ("~", ScalarTag::Null),
            ("Null", ScalarTag::Null),
            ("nUll", ScalarTag::Str),
            ("yes", ScalarTag::Bool),
            ("No", ScalarTag::Bool),
            ("OFF", ScalarTag::Bool),
            ("y", ScalarTag::Str),
            ("12", ScalarTag::Int),
            ("-0x1F", ScalarTag::Int),
            ("010", ScalarTag::Int),
            ("1_000", ScalarTag::Int),
            ("1:30", ScalarTag::Int),
            ("08", ScalarTag::Str),
            ("1.5", ScalarTag::Float),
            ("1.", ScalarTag::Float),
            (".5", ScalarTag::Float),
            ("-.inf", ScalarTag::Float),
            (".NaN", ScalarTag::Float),
            ("1.5e+3", ScalarTag::Float),
            ("1.5e3", ScalarTag::Str),
            ("1e-3", ScalarTag::Str),
            ("2024-01-31", ScalarTag::Timestamp),
            ("2024-01-31 10:00:00", ScalarTag::Timestamp),
            ("<<", ScalarTag::Merge),
            ("=", ScalarTag::Value),
            ("1.2.3", ScalarTag::Str),
        ] {
            assert_eq!(resolve_plain(text, false), tag, "{text:?}");
        }
    }

    #[test]
    fn design_files_read_exponent_floats() {
        for text in ["1e-3", "1.5e3", "-2E5", ".5e1", "1.e2"] {
            assert_eq!(resolve_plain(text, true), ScalarTag::Float, "{text:?}");
        }
        assert_eq!(resolve_plain("e5", true), ScalarTag::Str);
        assert_eq!(resolve_plain("1e", true), ScalarTag::Str);
    }
}
