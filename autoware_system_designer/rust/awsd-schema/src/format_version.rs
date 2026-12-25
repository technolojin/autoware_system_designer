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

//! Format version utilities for `autoware_system_design_format` files.
//!
//! The `autoware_system_design_format` field in YAML design files declares which schema version the file
//! conforms to (e.g. `0.2.0`). A leading `v`/`V` and surrounding whitespace are accepted; the text of a
//! [`SemanticVersion`] is the canonical spelling that names a schema folder.
//!
//! Compatibility rule (semver-like):
//!   * **Major** must match exactly - a mismatch is an error that stops processing.
//!   * **Minor** or **patch** of the file newer than the tool → warning.

use std::fmt;
use std::sync::OnceLock;

use awsd_base::{pyfmt, Error, Result, Value};
use regex::Regex;

/// The `autoware_system_design_format` version supported by this tool.
///
/// YAML design files declare their format version via the `autoware_system_design_format` field (e.g. `0.2.0`).
/// The tool accepts files whose *major* version matches and whose *minor* version is less-than-or-equal-to
/// this version.
pub const DESIGN_FORMAT_VERSION: &str = "0.5.0";

/// A parsed semantic version (major, minor, patch).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SemanticVersion {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl SemanticVersion {
    pub const fn new(major: u64, minor: u64, patch: u64) -> Self {
        SemanticVersion { major, minor, patch }
    }

    /// `(major, minor, patch)`, which orders versions.
    pub fn key(&self) -> (u64, u64, u64) {
        (self.major, self.minor, self.patch)
    }
}

impl fmt::Display for SemanticVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

fn version_re() -> &'static Regex {
    static VERSION_RE: OnceLock<Regex> = OnceLock::new();
    VERSION_RE.get_or_init(|| Regex::new(r"^[vV]?(\d+)\.(\d+)\.(\d+)$").expect("version pattern"))
}

/// `int(text)` of a run of decimal digits of any script; None when the number does not fit.
fn digits_value(text: &str) -> Option<u64> {
    text.chars().try_fold(0u64, |value, c| {
        value.checked_mul(10)?.checked_add(u64::from(pyfmt::decimal_digit(c)?))
    })
}

fn invalid_version(raw: &str) -> Box<Error> {
    Error::format_version(format!(
        "Invalid format version string: '{raw}'. Expected 'MAJOR.MINOR.PATCH' (e.g. '0.2.0')."
    ))
}

/// Parse a version string like `0.2.0` (with or without 'v' prefix).
///
/// Fails with a format version error if the string cannot be parsed. A component beyond 64 bits is rejected
/// as invalid.
pub fn parse_format_version_str(raw: &str) -> Result<SemanticVersion> {
    let stripped = pyfmt::strip(raw);
    let captures = version_re().captures(stripped).ok_or_else(|| invalid_version(raw))?;
    let number = |index: usize| captures.get(index).and_then(|m| digits_value(m.as_str()));
    match (number(1), number(2), number(3)) {
        (Some(major), Some(minor), Some(patch)) => Ok(SemanticVersion { major, minor, patch }),
        _ => Err(invalid_version(raw)),
    }
}

/// Parse the value of a format version field; a value that is no string is a format version error.
pub fn parse_format_version(raw: &Value) -> Result<SemanticVersion> {
    match raw {
        Value::Str(text) => parse_format_version_str(text),
        other => Err(Error::format_version(format!(
            "Format version must be a string, got {}: {}",
            other.py_type_name(),
            other.py_repr()
        ))),
    }
}

/// Return the format version supported by this tool.
pub fn get_supported_format_version() -> SemanticVersion {
    static SUPPORTED: OnceLock<SemanticVersion> = OnceLock::new();
    *SUPPORTED.get_or_init(|| parse_format_version_str(DESIGN_FORMAT_VERSION).expect("supported format version"))
}

/// Result of a format-version compatibility check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionCheckResult {
    pub compatible: bool,
    pub message: String,
    pub file_version: Option<SemanticVersion>,
    pub supported_version: Option<SemanticVersion>,
    pub newer: bool,
}

/// Check whether `raw_version` is compatible with the tool.
///
/// Compatibility rules:
/// * Missing version (no value or null) → warning (compatible, the message describes the issue).
/// * Same major & file version ≤ tool version → fully compatible.
/// * Major mismatch → incompatible (error, must stop).
/// * File minor or patch newer than the tool's → compatible with warning (`newer`). The file may use features
///   unknown to this tool version; the build proceeds but the mismatch is tracked so that it can be surfaced if
///   the build fails for another reason.
pub fn check_format_version(raw_version: Option<&Value>) -> VersionCheckResult {
    check_format_version_against(raw_version, get_supported_format_version())
}

/// [`check_format_version`] for a tool that supports `supported`.
pub fn check_format_version_against(raw_version: Option<&Value>, supported: SemanticVersion) -> VersionCheckResult {
    let raw_version = match raw_version {
        None | Some(Value::Null) => {
            return VersionCheckResult {
                compatible: true,
                message: format!(
                    "Missing 'autoware_system_design_format' field. \
                     Consider adding 'autoware_system_design_format: {supported}'."
                ),
                file_version: None,
                supported_version: Some(supported),
                newer: false,
            };
        }
        Some(raw_version) => raw_version,
    };

    let file_ver = match parse_format_version(raw_version) {
        Ok(file_ver) => file_ver,
        Err(error) => {
            return VersionCheckResult {
                compatible: false,
                message: error.message.clone(),
                file_version: None,
                supported_version: Some(supported),
                newer: false,
            };
        }
    };

    if file_ver.major != supported.major {
        return VersionCheckResult {
            compatible: false,
            message: format!(
                "Incompatible format version: file declares {file_ver} but this tool supports major version {} \
                 (supported: {supported}).",
                supported.major
            ),
            file_version: Some(file_ver),
            supported_version: Some(supported),
            newer: false,
        };
    }

    if (file_ver.minor, file_ver.patch) > (supported.minor, supported.patch) {
        return VersionCheckResult {
            compatible: true,
            newer: true,
            message: format!(
                "Format version {file_ver} is newer than the supported {supported}. \
                 Some features may not be fully supported. Consider upgrading autoware_system_designer."
            ),
            file_version: Some(file_ver),
            supported_version: Some(supported),
        };
    }

    VersionCheckResult {
        compatible: true,
        message: format!("Format version {file_ver} is compatible (supported: {supported})."),
        file_version: Some(file_ver),
        supported_version: Some(supported),
        newer: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newer_minor_or_patch_is_flagged() {
        let supported = SemanticVersion::new(0, 4, 1);
        let cases = [
            ("0.3.0", true, false),
            ("0.4.0", true, false),
            ("0.4.1", true, false),
            ("0.4.2", true, true),
            ("0.5.0", true, true),
            ("1.0.0", false, false),
            ("v0.4.1", true, false),
            ("V0.4.2", true, true),
            (" 0.4.1 ", true, false),
        ];
        for (declared, compatible, newer) in cases {
            let result = check_format_version_against(Some(&Value::from(declared)), supported);
            assert_eq!((result.compatible, result.newer), (compatible, newer), "{declared}");
        }
    }

    #[test]
    fn version_text_is_the_canonical_spelling() {
        let version = parse_format_version_str(" v0.4.1\n").unwrap();
        assert_eq!(version, SemanticVersion::new(0, 4, 1));
        assert_eq!(version.to_string(), "0.4.1");
        assert_eq!(
            parse_format_version_str("٠.٥.١٢").unwrap(),
            SemanticVersion::new(0, 5, 12)
        );
    }

    #[test]
    fn version_that_does_not_parse_states_why() {
        let error = parse_format_version_str("0.4").unwrap_err();
        assert_eq!(
            error.message,
            "Invalid format version string: '0.4'. Expected 'MAJOR.MINOR.PATCH' (e.g. '0.2.0')."
        );
        assert_eq!(error.kind, awsd_base::ErrorKind::FormatVersion);
        let error = parse_format_version(&Value::Float(0.5)).unwrap_err();
        assert_eq!(error.message, "Format version must be a string, got float: 0.5");
    }

    #[test]
    fn missing_version_is_compatible_with_a_hint() {
        let result = check_format_version(None);
        assert!(result.compatible && !result.newer);
        assert_eq!(
            result.message,
            "Missing 'autoware_system_design_format' field. Consider adding 'autoware_system_design_format: 0.5.0'."
        );
        assert_eq!(check_format_version(Some(&Value::Null)), result);
    }

    #[test]
    fn major_mismatch_is_incompatible() {
        let result = check_format_version(Some(&Value::from("1.0.0")));
        assert!(!result.compatible);
        assert_eq!(
            result.message,
            "Incompatible format version: file declares 1.0.0 but this tool supports major version 0 \
             (supported: 0.5.0)."
        );
    }
}
