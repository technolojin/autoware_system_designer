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

//! Paths as text, with the operations of Python's `os.path` on POSIX.
//!
//! Manifests, exports and messages hold paths the Python builder made with `os.path`; a path that is joined,
//! normalized or made relative here reads the same.

use std::collections::HashMap;
use std::path::Path;

pub const SEP: char = '/';

pub fn is_abs(path: &str) -> bool {
    path.starts_with(SEP)
}

/// `os.path.join`: an absolute part drops what precedes it.
pub fn join(base: &str, parts: &[&str]) -> String {
    let mut out = base.to_string();
    for part in parts {
        if part.starts_with(SEP) {
            out = (*part).to_string();
        } else if out.is_empty() || out.ends_with(SEP) {
            out.push_str(part);
        } else {
            out.push(SEP);
            out.push_str(part);
        }
    }
    out
}

/// `os.path.join(a, b)`.
pub fn join2(base: &str, part: &str) -> String {
    join(base, &[part])
}

/// `os.path.normpath`: `.` and empty parts dropped, `..` resolved as text.
pub fn normpath(path: &str) -> String {
    if path.is_empty() {
        return ".".to_string();
    }
    // POSIX keeps exactly two leading slashes apart from one or from three and more.
    let leading = if path.starts_with("//") && !path.starts_with("///") {
        2
    } else {
        usize::from(path.starts_with(SEP))
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split(SEP) {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|last| *last != "..") {
                    parts.pop();
                } else if leading == 0 {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    let joined = parts.join("/");
    let prefix = "/".repeat(leading);
    if joined.is_empty() && prefix.is_empty() {
        ".".to_string()
    } else {
        format!("{prefix}{joined}")
    }
}

/// `os.path.abspath`: joined to the working directory when relative, then normalized.
pub fn abspath(path: &str) -> String {
    if is_abs(path) {
        return normpath(path);
    }
    let cwd = std::env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "/".to_string());
    normpath(&join2(&cwd, path))
}

/// `os.path.split`: what precedes the last slash, and what follows it.
fn split(path: &str) -> (&str, &str) {
    let (head, tail) = path.split_at(path.rfind(SEP).map_or(0, |index| index + 1));
    let trimmed = head.trim_end_matches(SEP);
    (if trimmed.is_empty() { head } else { trimmed }, tail)
}

/// `rest` joined to `path` with every symbolic link on the way resolved; false when a link leads to itself.
///
/// `seen` holds the links met: None while one is being resolved, then what it resolves to.
fn join_real_path(mut path: String, mut rest: &str, seen: &mut HashMap<String, Option<String>>) -> (String, bool) {
    if let Some(relative) = rest.strip_prefix(SEP) {
        rest = relative;
        path = SEP.to_string();
    }
    while !rest.is_empty() {
        let (name, remaining) = rest.split_once(SEP).unwrap_or((rest, ""));
        rest = remaining;
        if name.is_empty() || name == "." {
            continue;
        }
        if name == ".." {
            // The parent of what is resolved so far, which is not the parent of a link as written.
            path = if path.is_empty() {
                "..".to_string()
            } else {
                match split(&path) {
                    (head, "..") => join(head, &["..", ".."]),
                    (head, _) => head.to_string(),
                }
            };
            continue;
        }
        let new_path = join2(&path, name);
        let target = match std::fs::symlink_metadata(&new_path) {
            Ok(metadata) if metadata.file_type().is_symlink() => std::fs::read_link(&new_path).ok(),
            _ => None,
        };
        let Some(target) = target else {
            path = new_path;
            continue;
        };
        match seen.get(&new_path) {
            Some(Some(resolved)) => {
                path = resolved.clone();
                continue;
            }
            // The link is being resolved: it leads to itself.
            Some(None) => return (join2(&new_path, rest), false),
            None => {}
        }
        seen.insert(new_path.clone(), None);
        let (resolved, ok) = join_real_path(path, &target.to_string_lossy(), seen);
        if !ok {
            return (join2(&resolved, rest), false);
        }
        seen.insert(new_path, Some(resolved.clone()));
        path = resolved;
    }
    (path, true)
}

/// `os.path.realpath`: absolute, with the symbolic links resolved; a part that does not exist is kept as text.
pub fn realpath(path: &str) -> String {
    let (resolved, _) = join_real_path(String::new(), path, &mut HashMap::new());
    abspath(&resolved)
}

/// `os.path.relpath(path, start)`.
pub fn relpath(path: &str, start: &str) -> String {
    let path = abspath(path);
    let start = abspath(start);
    let path_parts: Vec<&str> = path.split(SEP).filter(|p| !p.is_empty()).collect();
    let start_parts: Vec<&str> = start.split(SEP).filter(|p| !p.is_empty()).collect();
    let common = path_parts.iter().zip(&start_parts).take_while(|(a, b)| a == b).count();
    let mut parts: Vec<&str> = vec![".."; start_parts.len() - common];
    parts.extend(&path_parts[common..]);
    if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("/")
    }
}

/// `os.path.basename`: what follows the last slash.
pub fn basename(path: &str) -> &str {
    match path.rfind(SEP) {
        Some(index) => &path[index + 1..],
        None => path,
    }
}

/// `os.path.dirname`: what precedes the last slash, without trailing slashes unless it is the root.
pub fn dirname(path: &str) -> &str {
    match path.rfind(SEP) {
        Some(index) => {
            let head = &path[..=index];
            let trimmed = head.trim_end_matches(SEP);
            if trimmed.is_empty() {
                head
            } else {
                trimmed
            }
        }
        None => "",
    }
}

/// `os.path.splitext`: the extension starts at the last dot of the base name, leading dots apart.
pub fn splitext(path: &str) -> (&str, &str) {
    let name_start = path.rfind(SEP).map_or(0, |index| index + 1);
    let name = &path[name_start..];
    let stripped = name.trim_start_matches('.');
    match stripped.rfind('.') {
        Some(index) => {
            let split = name_start + (name.len() - stripped.len()) + index;
            (&path[..split], &path[split..])
        }
        None => (path, ""),
    }
}

/// `str(Path(text))`: repeated slashes, `.` parts and a trailing slash dropped; `..` is kept.
pub fn pathlib_str(path: &str) -> String {
    if path.is_empty() {
        return ".".to_string();
    }
    let leading = if path.starts_with("//") && !path.starts_with("///") {
        "//"
    } else if path.starts_with(SEP) {
        "/"
    } else {
        ""
    };
    let parts: Vec<&str> = path.split(SEP).filter(|p| !p.is_empty() && *p != ".").collect();
    let joined = parts.join("/");
    if leading.is_empty() && joined.is_empty() {
        ".".to_string()
    } else {
        format!("{leading}{joined}")
    }
}

pub fn exists(path: &str) -> bool {
    Path::new(path).exists()
}

pub fn is_file(path: &str) -> bool {
    Path::new(path).is_file()
}

pub fn is_dir(path: &str) -> bool {
    Path::new(path).is_dir()
}

/// Names in a directory, sorted as Python sorts strings.
pub fn sorted_listdir(path: &str) -> std::io::Result<Vec<String>> {
    let mut names: Vec<String> = std::fs::read_dir(path)?
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_and_normpath_match_python() {
        assert_eq!(join("/a", &["b", "c"]), "/a/b/c");
        assert_eq!(join("/a/", &["b"]), "/a/b");
        assert_eq!(join("/a", &["/b"]), "/b");
        assert_eq!(join("", &["b"]), "b");
        assert_eq!(join("/a", &["launcher/"]), "/a/launcher/");
        assert_eq!(normpath("/a/./b//../c/"), "/a/c");
        assert_eq!(normpath("a/../.."), "..");
        assert_eq!(normpath("/.."), "/");
        assert_eq!(normpath("//a"), "//a");
        assert_eq!(normpath("///a"), "/a");
        assert_eq!(normpath(""), ".");
    }

    #[test]
    fn relpath_and_names_match_python() {
        assert_eq!(relpath("/a/b/c", "/a"), "b/c");
        assert_eq!(relpath("/a", "/a/b"), "..");
        assert_eq!(relpath("/a", "/a"), ".");
        assert_eq!(relpath("/x/y", "/a/b"), "../../x/y");
        assert_eq!(basename("/a/b.yaml"), "b.yaml");
        assert_eq!(basename("/a/b/"), "");
        assert_eq!(dirname("/a/b.yaml"), "/a");
        assert_eq!(dirname("/a"), "/");
        assert_eq!(dirname("a"), "");
        assert_eq!(splitext("/a/b.node.yaml"), ("/a/b.node", ".yaml"));
        assert_eq!(splitext("/a/.hidden"), ("/a/.hidden", ""));
        assert_eq!(pathlib_str("a//b/./c/"), "a/b/c");
        assert_eq!(pathlib_str("./a/../b"), "a/../b");
    }

    #[test]
    fn realpath_keeps_the_part_that_does_not_exist() {
        assert_eq!(realpath("/nonexistent-root-dir/a/../b"), "/nonexistent-root-dir/b");
    }
}
