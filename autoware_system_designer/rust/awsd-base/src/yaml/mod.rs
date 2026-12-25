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

//! YAML as PyYAML 6 reads and writes it.
//!
//! Design files, parameter files and manifests were read with `yaml.safe_load` and written with
//! `yaml.safe_dump`. Reading follows YAML 1.1 as PyYAML scans and resolves it (`yes` is a bool, `010` is octal,
//! `1e3` is a string), and writing follows PyYAML's emitter, so a file written here is the file Python wrote.
//! The scanner, the parser and the emitter are ports of PyYAML's and keep its function names.
//!
//! What differs from PyYAML: a timestamp stays the text it was written as (`loads_timestamp` tells one) and the
//! tags `!!binary`, `!!set`, `!!omap` and `!!pairs` are rejected, because a `Value` has no type for them; an
//! integer outside 64 bits and a structure that holds itself through an alias are rejected; `dump` never writes
//! an anchor, because a `Value` has no identity to share.
//!
//! A design file was read by libyaml (PyYAML's C loader) first and by PyYAML's own loader when that failed, so
//! `Flavor::Design` reads the same way: as libyaml where the two differ and both accept the document (a tab
//! after a value, a `?` inside a plain scalar in brackets, the place of a value left empty in brackets), with
//! the error text of PyYAML's loader.

mod dump;
mod load;
mod parser;
mod resolver;
mod scanner;

use std::fmt;

pub use dump::{dump, dump_styled, DumpOptions, DumperStyle};
pub use load::{load, load_with_source, loads_timestamp, root_kind, RootKind};

use scanner::Pos;

/// Which loader of the Python builder reads a document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flavor {
    /// `yaml.safe_load`.
    Safe,
    /// The loader of design files: `yaml.safe_load` that also reads a plain scalar in exponent notation
    /// (`1e-3`) as a float, as rcl and YAML 1.2 do.
    Design,
}

/// A document that cannot be read. The message is the text of PyYAML's error for a text given as a string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct YamlError {
    pub message: String,
}

/// Where a problem is, with the line it is on and a caret under the place: `str(Mark)` of PyYAML.
fn describe_mark(buffer: &[char], mark: Pos) -> String {
    const MAX_LENGTH: usize = 75;
    let is_end = |ch: char| matches!(ch, '\0' | '\r' | '\n' | '\u{85}' | '\u{2028}' | '\u{2029}');
    let pointer = mark.index.min(buffer.len());
    let mut head = "";
    let mut start = pointer;
    while start > 0 && !is_end(buffer[start - 1]) {
        start -= 1;
        if 2 * (pointer - start) > MAX_LENGTH - 2 {
            head = " ... ";
            start += 5;
            break;
        }
    }
    let mut tail = "";
    let mut end = pointer;
    while end < buffer.len() && !is_end(buffer[end]) {
        end += 1;
        if 2 * (end - pointer) > MAX_LENGTH - 2 {
            tail = " ... ";
            end -= 5;
            break;
        }
    }
    let snippet: String = buffer[start..end].iter().collect();
    format!(
        "  in \"<unicode string>\", line {}, column {}:\n    {head}{snippet}{tail}\n    {}^",
        mark.line + 1,
        mark.column + 1,
        " ".repeat(pointer - start + head.len())
    )
}

impl YamlError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        YamlError {
            message: message.into(),
        }
    }

    /// `str(MarkedYAMLError(context, context_mark, problem, problem_mark))`.
    pub(crate) fn marked(
        buffer: &[char],
        context: Option<&str>,
        context_mark: Option<Pos>,
        problem: &str,
        problem_mark: Pos,
    ) -> Self {
        let mut lines = Vec::new();
        if let Some(context) = context {
            lines.push(context.to_string());
        }
        if let Some(context_mark) = context_mark {
            // The context is placed only when it is elsewhere than the problem.
            if context_mark.line != problem_mark.line || context_mark.column != problem_mark.column {
                lines.push(describe_mark(buffer, context_mark));
            }
        }
        lines.push(problem.to_string());
        lines.push(describe_mark(buffer, problem_mark));
        YamlError::new(lines.join("\n"))
    }
}

impl fmt::Display for YamlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for YamlError {}
