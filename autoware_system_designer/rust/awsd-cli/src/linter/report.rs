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

//! Error reporting for the linter.

use awsd_base::{Map, Value};

/// One error or warning of a file: its message and, where known, the place in the file it is about.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LintIssue {
    pub message: String,
    pub line: Option<u32>,
    pub column: Option<u32>,
    pub yaml_path: Option<String>,
}

impl LintIssue {
    /// The issue as the record a report holds: `message`, then the keys of the place that are known.
    pub fn to_value(&self) -> Value {
        let mut record = Map::new();
        record.insert("message", self.message.as_str());
        if let Some(line) = self.line {
            record.insert("line", i64::from(line));
        }
        if let Some(column) = self.column {
            record.insert("column", i64::from(column));
        }
        if let Some(yaml_path) = &self.yaml_path {
            record.insert("yaml_path", yaml_path.as_str());
        }
        Value::Map(record)
    }
}

/// Container for linting results for a single file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LintResult {
    /// Path to the file being linted
    pub file_path: String,
    pub errors: Vec<LintIssue>,
    pub warnings: Vec<LintIssue>,
}

impl LintResult {
    /// Initialize lint result of the file at `file_path`.
    pub fn new(file_path: impl Into<String>) -> Self {
        LintResult {
            file_path: file_path.into(),
            errors: Vec::new(),
            warnings: Vec::new(),
        }
    }

    /// Add an error message, with the line, column and YAML path where the error occurred when they are known.
    pub fn add_error(
        &mut self,
        message: impl Into<String>,
        line: Option<u32>,
        column: Option<u32>,
        yaml_path: Option<&str>,
    ) {
        self.errors.push(LintIssue {
            message: message.into(),
            line,
            column,
            yaml_path: yaml_path.map(str::to_string),
        });
    }

    /// Add a warning message, with the line, column and YAML path where the warning occurred when they are known.
    pub fn add_warning(
        &mut self,
        message: impl Into<String>,
        line: Option<u32>,
        column: Option<u32>,
        yaml_path: Option<&str>,
    ) {
        self.warnings.push(LintIssue {
            message: message.into(),
            line,
            column,
            yaml_path: yaml_path.map(str::to_string),
        });
    }

    /// Add an error message that names no place.
    pub fn error(&mut self, message: impl Into<String>) {
        self.add_error(message, None, None, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use awsd_base::json::{dumps, JsonStyle};

    #[test]
    fn an_issue_holds_the_keys_of_what_is_known() {
        let mut result = LintResult::new("A.node.yaml");
        result.error("plain");
        result.add_error("placed", Some(3), Some(7), Some("/name"));
        result.add_warning("pathed", None, None, Some(""));
        assert_eq!(
            dumps(&result.errors[0].to_value(), JsonStyle::Default),
            r#"{"message": "plain"}"#
        );
        assert_eq!(
            dumps(&result.errors[1].to_value(), JsonStyle::Default),
            r#"{"message": "placed", "line": 3, "column": 7, "yaml_path": "/name"}"#
        );
        assert_eq!(
            dumps(&result.warnings[0].to_value(), JsonStyle::Default),
            r#"{"message": "pathed", "yaml_path": ""}"#
        );
    }
}
