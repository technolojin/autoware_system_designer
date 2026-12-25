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

//! Where a value of a design file was written.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

/// Line and column of a node of a document, both counted from 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mark {
    pub line: u32,
    pub column: u32,
}

/// Marks of the nodes of a document by JSON pointer (`/parameters/0/value`); the root is `""`.
pub type SourceMap = HashMap<String, Mark>;

/// Escape one token of a JSON pointer: `~` as `~0`, `/` as `~1`.
pub fn json_pointer_escape(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SourceLocation {
    pub file_path: Option<PathBuf>,
    pub yaml_path: Option<String>,
    pub line: Option<u32>,
    pub column: Option<u32>,
}

impl SourceLocation {
    pub fn file(path: impl Into<PathBuf>) -> Self {
        SourceLocation {
            file_path: Some(path.into()),
            ..Default::default()
        }
    }

    /// Location of a JSON pointer in a file, with the mark its source map holds for it.
    pub fn of(source_map: Option<&SourceMap>, file_path: Option<&Path>, yaml_path: Option<&str>) -> Self {
        let mark = match (source_map, yaml_path) {
            (Some(map), Some(path)) if !map.is_empty() && !path.is_empty() => map.get(path),
            _ => None,
        };
        SourceLocation {
            file_path: file_path.map(Path::to_path_buf),
            yaml_path: yaml_path.map(str::to_string),
            line: mark.map(|m| m.line),
            column: mark.map(|m| m.column),
        }
    }
}

/// Root to write a path relative to: the override of the environment, or what holds `src`, `install`, `build` or
/// `log`, whichever of these names is tried first and found.
fn infer_workspace_root(path: &Path) -> Option<PathBuf> {
    if let Ok(root) = std::env::var("AUTOWARE_SYSTEM_DESIGNER_SOURCE_ROOT") {
        if !root.is_empty() {
            return Some(PathBuf::from(root));
        }
    }
    let parts: Vec<Component> = path.components().collect();
    for marker in ["src", "install", "build", "log"] {
        let Some(index) = parts.iter().position(|part| part.as_os_str() == marker) else {
            continue;
        };
        if index == 0 {
            return None;
        }
        return Some(parts[..index].iter().collect());
    }
    None
}

fn format_file_path(path: &Path) -> String {
    match infer_workspace_root(path) {
        Some(root) => match path.strip_prefix(&root) {
            Ok(relative) => relative.display().to_string(),
            Err(_) => path.display().to_string(),
        },
        None => path.display().to_string(),
    }
}

/// Suffix of a message naming where its subject was written; empty without a location.
pub fn format_source(location: Option<&SourceLocation>) -> String {
    let Some(location) = location else {
        return String::new();
    };
    let mut parts = Vec::new();
    if let Some(file_path) = &location.file_path {
        let file_path = format_file_path(file_path);
        parts.push(match (location.line, location.column) {
            (Some(line), Some(column)) => format!("source= {file_path}:{line}:{column} "),
            (Some(line), None) => format!("source= {file_path}:{line} "),
            _ => format!("source= {file_path} "),
        });
    }
    if let Some(yaml_path) = location.yaml_path.as_deref().filter(|p| !p.is_empty()) {
        parts.push(format!("yaml_path={yaml_path}"));
    }
    if parts.is_empty() {
        return String::new();
    }
    format!(" ({})", parts.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_is_written_relative_to_the_workspace() {
        let mut map = SourceMap::new();
        map.insert("/name".to_string(), Mark { line: 3, column: 7 });
        let location = SourceLocation::of(Some(&map), Some(Path::new("/ws/src/pkg/A.node.yaml")), Some("/name"));
        assert_eq!(
            format_source(Some(&location)),
            " (source= src/pkg/A.node.yaml:3:7  yaml_path=/name)"
        );
        let location = SourceLocation::of(None, Some(Path::new("/tmp/A.node.yaml")), None);
        assert_eq!(format_source(Some(&location)), " (source= /tmp/A.node.yaml )");
        assert_eq!(format_source(Some(&SourceLocation::default())), "");
        assert_eq!(format_source(None), "");
    }
}
