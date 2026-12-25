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

//! Linter package for autoware_system_design_format validation.

pub mod file_linter;
pub mod naming_linter;
pub mod report;
pub mod run_lint;
pub mod structure_linter;
#[cfg(test)]
mod tests;

use awsd_model::model::config::EXPERIMENTAL_FILE_SUFFIXES;

use crate::linter::file_linter::FileLinter;
use crate::linter::naming_linter::NamingLinter;
pub use crate::linter::report::LintResult;
use crate::linter::structure_linter::StructureLinter;

/// Lint a list of YAML files: one result per file, in the order of the files.
pub fn lint_files(file_paths: &[String]) -> Vec<LintResult> {
    lint_files_with(&StructureLinter::new(), file_paths)
}

/// Lint a list of YAML files with the given linter of their structure.
fn lint_files_with(structure_linter: &StructureLinter, file_paths: &[String]) -> Vec<LintResult> {
    let mut results = Vec::new();

    let naming_linter = NamingLinter::new();
    let file_linter = FileLinter::new();

    for file_path in file_paths {
        let mut result = LintResult::new(file_path.as_str());

        // Run all linters
        let linted = file_linter
            .lint(file_path, &mut result)
            .and_then(|()| structure_linter.lint(file_path, &mut result))
            .and_then(|()| naming_linter.lint(file_path, &mut result));
        if let Err(error) = linted {
            result.error(format!("Unexpected error during linting: {}", error.message));
        }

        // Issues of the experimental E/E design files are reported, never fail the lint.
        if EXPERIMENTAL_FILE_SUFFIXES
            .iter()
            .any(|suffix| file_path.ends_with(suffix))
        {
            let errors = std::mem::take(&mut result.errors);
            result.warnings.extend(errors);
        }

        results.push(result);
    }

    results
}
