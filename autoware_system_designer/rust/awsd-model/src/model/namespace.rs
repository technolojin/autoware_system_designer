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

//! Namespaces of instances: the path segments of an instance with its communication domain, and the
//! comparisons and patterns of node paths.

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

use awsd_base::common::naming::generate_unique_id;
use awsd_base::{pyfmt, Value};

#[derive(Debug, Default)]
struct NamespaceInner {
    segments: Vec<String>,
    /// Communication domain of the instance on this path; names are unique within one domain.
    domain: String,
}

/// Namespace utility container: the segments of a path and the communication domain of the instance on it.
///
/// A namespace is a shared object. Cloning the handle shares it: the path of an instance is held by the
/// instance, by each of its ports, by the events of those ports and of its processes, and by its links, and
/// placing the instance in a communication domain (`set_domain`) changes the `unique_id` of all of them.
///
/// A new object is made by:
///
/// - `Namespace::new()`, `Namespace::of(segments)` and `Namespace::with_domain(segments, domain)` for a
///   namespace made from a plain list, which has no domain unless one is given;
/// - `copy()` for `Namespace(other)`: the segments are copied and the copy stays in the domain of `other`,
///   but it is another object, so a later `set_domain` on either one does not reach the other;
/// - `from_path(...)`, which always makes a new object.
///
/// Who shares and who copies, in the model and in the builder:
///
/// - shared (clone the handle): `Port::new(.., namespace, ..)` and the `PortEvent` it makes, `Link::new(..,
///   namespace)`, `Event::new`, `EventChain::new` and its nested conditions, `QueueEvent::new`,
///   `Process::new` — the builder hands each of them the `resolved_path` of the instance;
/// - copied (`copy`): the namespace an instance is made with; the resolved path an instance is given later is
///   a new object in the domain of the path it replaces;
/// - plain lists of segments (`Vec<String>`), which no one shares: the topic of a port (`own_topic`,
///   `bridged_topic`, the arguments of `set_topic`) and the common namespaces the functions below resolve.
///
/// Two namespaces are equal when their segments are, whatever their domains, as two lists are; `same` tells
/// whether two handles are one object.
#[derive(Clone, Debug, Default)]
pub struct Namespace(Rc<RefCell<NamespaceInner>>);

/// A namespace in any of the forms the namespace functions take: a path text, a list of segments, a
/// `Namespace`, or none.
#[derive(Clone, Copy, Debug)]
pub enum NamespacePath<'a> {
    None,
    Text(&'a str),
    Segments(&'a [String]),
    Namespace(&'a Namespace),
}

impl<'a> From<&'a str> for NamespacePath<'a> {
    fn from(path: &'a str) -> Self {
        NamespacePath::Text(path)
    }
}

impl<'a> From<&'a String> for NamespacePath<'a> {
    fn from(path: &'a String) -> Self {
        NamespacePath::Text(path)
    }
}

impl<'a> From<&'a [String]> for NamespacePath<'a> {
    fn from(segments: &'a [String]) -> Self {
        NamespacePath::Segments(segments)
    }
}

impl<'a> From<&'a Vec<String>> for NamespacePath<'a> {
    fn from(segments: &'a Vec<String>) -> Self {
        NamespacePath::Segments(segments)
    }
}

impl<'a> From<&'a Namespace> for NamespacePath<'a> {
    fn from(namespace: &'a Namespace) -> Self {
        NamespacePath::Namespace(namespace)
    }
}

impl<'a, T: Into<NamespacePath<'a>>> From<Option<T>> for NamespacePath<'a> {
    fn from(path: Option<T>) -> Self {
        path.map_or(NamespacePath::None, Into::into)
    }
}

impl Namespace {
    /// The root namespace, in no domain.
    pub fn new() -> Namespace {
        Namespace::default()
    }

    /// A new namespace of the given segments, in no domain.
    pub fn of<I, S>(segments: I) -> Namespace
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Namespace::with_domain(segments, "")
    }

    /// A new namespace of the given segments in a communication domain.
    pub fn with_domain<I, S>(segments: I, domain: &str) -> Namespace
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Namespace(Rc::new(RefCell::new(NamespaceInner {
            segments: segments.into_iter().map(Into::into).collect(),
            domain: domain.to_string(),
        })))
    }

    /// A new namespace with the segments of this one; a copy of a namespace stays in its domain.
    pub fn copy(&self) -> Namespace {
        let inner = self.0.borrow();
        Namespace::with_domain(inner.segments.iter().cloned(), &inner.domain)
    }

    /// Build a namespace from a path string or segment sequence.
    ///
    /// Examples:
    ///     "/a/b" -> ["a", "b"]
    ///     "a//b/" -> ["a", "b"]
    ///     ["a", "b"] -> ["a", "b"]
    ///     None -> []
    ///
    /// The segments of a text and of a list are taken without the white space around them, and the empty ones
    /// are dropped; a `Namespace` is copied as it is, with its domain.
    pub fn from_path<'a>(path: impl Into<NamespacePath<'a>>) -> Namespace {
        fn clean<'s>(segments: impl Iterator<Item = &'s str>) -> Namespace {
            Namespace::of(segments.map(pyfmt::strip).filter(|segment| !segment.is_empty()))
        }
        match path.into() {
            NamespacePath::None => Namespace::new(),
            NamespacePath::Namespace(namespace) => namespace.copy(),
            NamespacePath::Text(text) => clean(text.split('/')),
            NamespacePath::Segments(segments) => clean(segments.iter().map(String::as_str)),
        }
    }

    /// The segments, copied: `list(namespace)`.
    pub fn segments(&self) -> Vec<String> {
        self.0.borrow().segments.clone()
    }

    /// The segments followed by `more`: `list(namespace) + more`.
    pub fn joined<S: AsRef<str>>(&self, more: &[S]) -> Vec<String> {
        let mut segments = self.segments();
        segments.extend(more.iter().map(|segment| segment.as_ref().to_string()));
        segments
    }

    /// Run `read` on the segments and the domain without copying them.
    pub fn with<R>(&self, read: impl FnOnce(&[String], &str) -> R) -> R {
        let inner = self.0.borrow();
        read(&inner.segments, &inner.domain)
    }

    pub fn len(&self) -> usize {
        self.0.borrow().segments.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.borrow().segments.is_empty()
    }

    /// Communication domain of the instance on this path; empty without one.
    pub fn domain(&self) -> String {
        self.0.borrow().domain.clone()
    }

    /// Place the path in a communication domain; every holder of this namespace sees it.
    pub fn set_domain(&self, domain: &str) {
        self.0.borrow_mut().domain = domain.to_string();
    }

    /// Whether the two handles are one object.
    pub fn same(&self, other: &Namespace) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    /// Unique id of something named by `components` on this path, in the domain of the path.
    pub fn unique_id(&self, components: &[&str]) -> String {
        self.with(|segments, domain| generate_unique_id(segments, domain, components))
    }
}

/// The namespace string used by instances: `/` and the segments joined by `/`; `/` for the root namespace.
impl fmt::Display for Namespace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "/{}", self.0.borrow().segments.join("/"))
    }
}

/// Equality of the segments, as two lists compare; the domain takes no part.
impl PartialEq for Namespace {
    fn eq(&self, other: &Namespace) -> bool {
        self.same(other) || self.0.borrow().segments == other.0.borrow().segments
    }
}

impl PartialEq<[String]> for Namespace {
    fn eq(&self, other: &[String]) -> bool {
        self.0.borrow().segments == other
    }
}

impl PartialEq<Vec<String>> for Namespace {
    fn eq(&self, other: &Vec<String>) -> bool {
        &self.0.borrow().segments == other
    }
}

/// Resolve longest common namespace prefix from the given namespaces.
pub fn resolve_common_namespace<N: AsRef<[String]>>(namespaces: &[N]) -> Vec<String> {
    let Some((first, rest)) = namespaces.split_first() else {
        return Vec::new();
    };
    let mut common_namespace = first.as_ref().to_vec();
    for namespace in rest {
        let namespace = namespace.as_ref();
        let shared = common_namespace
            .iter()
            .zip(namespace)
            .take_while(|(left, right)| left == right)
            .count();
        common_namespace.truncate(shared);
        if common_namespace.is_empty() {
            break;
        }
    }
    common_namespace
}

/// Resolve common namespace from node-path style strings.
///
/// Path rules:
///   - Glob patterns use static prefix before wildcard.
///   - Plain paths are treated as node paths, so the last segment (node name) is removed.
pub fn resolve_common_namespace_from_paths<S: AsRef<str>>(paths: &[S]) -> Vec<String> {
    let namespace_list: Vec<Vec<String>> = paths
        .iter()
        .map(|path| path_pattern_to_namespace_segments(path.as_ref()))
        .collect();
    resolve_common_namespace(&namespace_list)
}

fn path_pattern_to_namespace_segments(path_pattern: &str) -> Vec<String> {
    let normalized_pattern = normalize_node_group_path(path_pattern);
    if normalized_pattern == "/" {
        return Vec::new();
    }

    let segments: Vec<&str> = normalized_pattern
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    if segments.is_empty() {
        return Vec::new();
    }

    let wildcard_index = segments.iter().position(|segment| segment.contains(['*', '?', '[']));
    let kept = wildcard_index.unwrap_or(segments.len() - 1);
    segments[..kept].iter().map(|segment| segment.to_string()).collect()
}

/// Resolve any namespace representation to `Namespace`.
pub fn resolve_namespace<'a>(path: impl Into<NamespacePath<'a>>) -> Namespace {
    Namespace::from_path(path)
}

/// Compare namespaces structurally instead of string comparison.
pub fn namespace_paths_equal<'a, 'b>(left: impl Into<NamespacePath<'a>>, right: impl Into<NamespacePath<'b>>) -> bool {
    resolve_namespace(left) == resolve_namespace(right)
}

/// Return true when `path` is under `parent` namespace.
///
/// Uses structural comparison after resolving both paths. With `include_self`, a path is under itself.
pub fn namespace_path_is_descendant<'a, 'b>(
    path: impl Into<NamespacePath<'a>>,
    parent: impl Into<NamespacePath<'b>>,
    include_self: bool,
) -> bool {
    let resolved_path = resolve_namespace(path).segments();
    let resolved_parent = resolve_namespace(parent).segments();

    if resolved_parent.len() > resolved_path.len() {
        return false;
    }

    if !include_self && resolved_parent.len() == resolved_path.len() {
        return false;
    }

    resolved_path[..resolved_parent.len()] == resolved_parent[..]
}

/// Return true when namespace resolves to root.
pub fn is_root_namespace<'a>(path: impl Into<NamespacePath<'a>>) -> bool {
    resolve_namespace(path).is_empty()
}

/// Whether a node path is a glob pattern.
pub fn has_path_wildcard(path: &str) -> bool {
    path.contains(['*', '?', '['])
}

/// Whether a parameter set node target, a path or a pattern, lies at or below `scope`.
///
/// A pattern is placed by its static prefix; the root namespace reaches every scope. A target that is no
/// string lies in no scope.
pub fn node_target_in_scope<'a>(node_target: &Value, scope: impl Into<NamespacePath<'a>>) -> bool {
    let Value::Str(node_target) = node_target else {
        return false;
    };
    let target = if has_path_wildcard(node_target) {
        let prefix = resolve_common_namespace_from_paths(&[node_target]);
        if prefix.is_empty() {
            String::new()
        } else {
            format!("/{}", prefix.join("/"))
        }
    } else {
        node_target.clone()
    };
    is_root_namespace(&target) || namespace_path_is_descendant(&target, scope, true)
}

pub fn normalize_node_group_path(raw_path: &str) -> String {
    let mut path = pyfmt::strip(raw_path).to_string();
    if !path.starts_with('/') {
        path.insert(0, '/');
    }

    if path.chars().count() > 1 && path.ends_with('/') {
        path.truncate(path.trim_end_matches('/').len());
    }

    path
}

pub fn node_group_pattern_matches(pattern: &str, node_path: &str) -> bool {
    let normalized_pattern = normalize_node_group_path(pattern);
    let normalized_node_path = normalize_node_group_path(node_path);

    // glob-style pattern (supports broad wildcard matching)
    if has_path_wildcard(&normalized_pattern) {
        return fnmatch(&normalized_node_path, &normalized_pattern);
    }

    // plain path: treat as prefix to include all nodes under the path
    if normalized_pattern == "/" {
        return true;
    }
    normalized_node_path == normalized_pattern || normalized_node_path.starts_with(&format!("{normalized_pattern}/"))
}

/// One part of a shell pattern.
#[derive(Debug, PartialEq)]
enum Glob {
    /// `*`: any text, a line break included.
    Star,
    /// `?`, and `[!]`: any one character.
    Any,
    /// `[]`: no character.
    Never,
    /// `[seq]` and `[!seq]`: one character in, or not in, the ranges.
    Set {
        negated: bool,
        ranges: Vec<(char, char)>,
    },
    Literal(char),
}

impl Glob {
    fn matches(&self, c: char) -> bool {
        match self {
            Glob::Star | Glob::Any => true,
            Glob::Never => false,
            Glob::Set { negated, ranges } => ranges.iter().any(|(low, high)| (*low..=*high).contains(&c)) != *negated,
            Glob::Literal(literal) => *literal == c,
        }
    }
}

/// Text of a character set of a shell pattern in the form `fnmatch.translate` gives a regular expression:
/// the ranges that hold no character removed, and backslashes, hyphens that make no range and the characters
/// of the set operations escaped.
fn set_text(pat: &[char], mut i: usize, j: usize) -> String {
    let escape_backslash = |text: &[char]| -> String {
        text.iter()
            .map(|c| if *c == '\\' { "\\\\".to_string() } else { c.to_string() })
            .collect()
    };
    let stuff = if !pat[i..j].contains(&'-') {
        escape_backslash(&pat[i..j])
    } else {
        let mut chunks: Vec<Vec<char>> = Vec::new();
        let mut k = if pat[i] == '!' { i + 2 } else { i + 1 };
        while let Some(offset) = pat.get(k..j).and_then(|rest| rest.iter().position(|c| *c == '-')) {
            k += offset;
            chunks.push(pat[i..k].to_vec());
            i = k + 1;
            k += 3;
        }
        let chunk = &pat[i..j];
        if !chunk.is_empty() {
            chunks.push(chunk.to_vec());
        } else if let Some(last) = chunks.last_mut() {
            last.push('-');
        }
        // Remove empty ranges: a range from a character to a lower one holds none.
        for k in (1..chunks.len()).rev() {
            let (Some(end), Some(start)) = (chunks[k - 1].last().copied(), chunks[k].first().copied()) else {
                continue;
            };
            if end > start {
                let tail = chunks.remove(k);
                chunks[k - 1].pop();
                chunks[k - 1].extend_from_slice(&tail[1..]);
            }
        }
        // Hyphens that create ranges are the ones between the chunks; the others are escaped.
        let escaped: Vec<String> = chunks
            .iter()
            .map(|chunk| escape_backslash(chunk).replace('-', "\\-"))
            .collect();
        escaped.join("-")
    };
    let mut escaped = String::new();
    for c in stuff.chars() {
        if matches!(c, '&' | '~' | '|') {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

/// Ranges of a character set written as a regular expression reads it between its brackets.
fn set_ranges(stuff: &[char]) -> Vec<(char, char)> {
    let mut ranges = Vec::new();
    let mut pos = 0;
    // One character of the set: the character after a backslash stands for itself.
    let take = |pos: &mut usize| -> Option<char> {
        let mut c = *stuff.get(*pos)?;
        *pos += 1;
        if c == '\\' {
            c = *stuff.get(*pos)?;
            *pos += 1;
        }
        Some(c)
    };
    while let Some(low) = take(&mut pos) {
        if stuff.get(pos) != Some(&'-') {
            ranges.push((low, low));
            continue;
        }
        pos += 1;
        match take(&mut pos) {
            Some(high) => ranges.push((low, high)),
            // A hyphen at the end of the set is a hyphen.
            None => {
                ranges.push((low, low));
                ranges.push(('-', '-'));
            }
        }
    }
    ranges
}

/// Parts of a shell pattern, as `fnmatch.translate` reads it. There is no way to quote meta-characters.
fn translate(pattern: &str) -> Vec<Glob> {
    let pat: Vec<char> = pattern.chars().collect();
    let n = pat.len();
    let mut parts = Vec::new();
    let mut i = 0;
    while i < n {
        let c = pat[i];
        i += 1;
        match c {
            // Consecutive `*` are one.
            '*' => {
                if parts.last() != Some(&Glob::Star) {
                    parts.push(Glob::Star);
                }
            }
            '?' => parts.push(Glob::Any),
            '[' => {
                let mut j = i;
                if j < n && pat[j] == '!' {
                    j += 1;
                }
                if j < n && pat[j] == ']' {
                    j += 1;
                }
                while j < n && pat[j] != ']' {
                    j += 1;
                }
                if j >= n {
                    // A bracket that is not closed is a bracket.
                    parts.push(Glob::Literal('['));
                    continue;
                }
                let stuff: Vec<char> = set_text(&pat, i, j).chars().collect();
                i = j + 1;
                match stuff.as_slice() {
                    [] => parts.push(Glob::Never),
                    ['!'] => parts.push(Glob::Any),
                    ['!', rest @ ..] => parts.push(Glob::Set {
                        negated: true,
                        ranges: set_ranges(rest),
                    }),
                    // A leading `^` or `[` is the character itself.
                    all => parts.push(Glob::Set {
                        negated: false,
                        ranges: set_ranges(all),
                    }),
                }
            }
            other => parts.push(Glob::Literal(other)),
        }
    }
    parts
}

/// Test whether `name` matches the shell pattern `pattern`, as `fnmatch.fnmatch` does on POSIX: case matters.
///
/// Patterns are Unix shell style:
///
/// - `*` matches everything, a `/` and a line break included
/// - `?` matches any single character
/// - `[seq]` matches any character in seq
/// - `[!seq]` matches any char not in seq
///
/// The whole of `name` has to match.
pub fn fnmatch(name: &str, pattern: &str) -> bool {
    let parts = translate(pattern);
    let text: Vec<char> = name.chars().collect();
    let (mut t, mut p) = (0, 0);
    // The last `*` passed and the place in the text it is tried from next.
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        match parts.get(p) {
            Some(Glob::Star) => {
                star = Some((p, t));
                p += 1;
            }
            Some(part) if part.matches(text[t]) => {
                p += 1;
                t += 1;
            }
            _ => match star {
                Some((star_part, tried)) => {
                    p = star_part + 1;
                    t = tried + 1;
                    star = Some((star_part, tried + 1));
                }
                None => return false,
            },
        }
    }
    parts[p.min(parts.len())..].iter().all(|part| *part == Glob::Star)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(segments: &[&str]) -> Vec<String> {
        segments.iter().map(|segment| segment.to_string()).collect()
    }

    #[test]
    fn a_namespace_is_shared_by_its_clones_and_copied_by_copy() {
        let path = Namespace::of(["a", "b"]);
        let shared = path.clone();
        let copy = path.copy();
        path.set_domain("main");
        assert_eq!(shared.domain(), "main");
        assert_eq!(copy.domain(), "");
        assert!(path.same(&shared) && !path.same(&copy));
        assert_eq!(path, copy);
        assert_eq!(path.copy().domain(), "main");
        assert_eq!(path.to_string(), "/a/b");
        assert_eq!(Namespace::new().to_string(), "/");
        assert_ne!(path.unique_id(&["port", "x"]), copy.unique_id(&["port", "x"]));
        assert_eq!(path.joined(&["c"]), list(&["a", "b", "c"]));
    }

    #[test]
    fn from_path_drops_empty_segments() {
        assert_eq!(Namespace::from_path("/a/b").segments(), list(&["a", "b"]));
        assert_eq!(Namespace::from_path("a// b /").segments(), list(&["a", "b"]));
        assert_eq!(
            Namespace::from_path(&list(&[" a", "", "b"])).segments(),
            list(&["a", "b"])
        );
        assert!(Namespace::from_path(None::<&str>).is_empty());
        let spaced = Namespace::with_domain([" a"], "d");
        let copied = Namespace::from_path(&spaced);
        assert_eq!(copied.segments(), list(&[" a"]));
        assert_eq!(copied.domain(), "d");
    }

    #[test]
    fn common_namespace_of_paths_and_patterns() {
        assert_eq!(
            resolve_common_namespace_from_paths(&["/a/b/n1", "/a/b/c/n2"]),
            list(&["a", "b"])
        );
        assert_eq!(
            resolve_common_namespace_from_paths(&["/a/b/*", "/a/c?/x"]),
            list(&["a"])
        );
        assert_eq!(resolve_common_namespace_from_paths(&["//"]), Vec::<String>::new());
        assert_eq!(resolve_common_namespace_from_paths::<&str>(&[]), Vec::<String>::new());
        assert_eq!(
            resolve_common_namespace(&[list(&["a", "b"]), list(&["a"]), list(&["a", "b"])]),
            list(&["a"])
        );
    }

    #[test]
    fn descendants_and_scopes() {
        assert!(namespace_paths_equal("/a/b/", &list(&["a", "b"])));
        assert!(namespace_path_is_descendant("/a/b", "/a", true));
        assert!(namespace_path_is_descendant("/a", "/a", true));
        assert!(!namespace_path_is_descendant("/a", "/a", false));
        assert!(!namespace_path_is_descendant("/a", "/a/b", true));
        assert!(is_root_namespace("//"));
        assert!(node_target_in_scope(&Value::from("/a/b/node"), "/a"));
        assert!(node_target_in_scope(&Value::from("/*"), "/a"));
        assert!(node_target_in_scope(&Value::from("/a/b*/x"), &Namespace::of(["a"])));
        assert!(!node_target_in_scope(&Value::from("/c/b*/x"), "/a"));
        assert!(!node_target_in_scope(&Value::Int(1), "/a"));
    }

    #[test]
    fn node_group_patterns() {
        assert_eq!(normalize_node_group_path(" a/b/ "), "/a/b");
        assert_eq!(normalize_node_group_path("//"), "");
        assert_eq!(normalize_node_group_path("/"), "/");
        assert!(node_group_pattern_matches("/a", "/a/b"));
        assert!(!node_group_pattern_matches("/a", "/ab"));
        assert!(node_group_pattern_matches("/", "/x"));
        assert!(node_group_pattern_matches("/a/*", "/a/b/c"));
        assert!(!node_group_pattern_matches("/a/?", "/a/bc"));
    }

    #[test]
    fn shell_patterns_match_as_fnmatch() {
        assert!(fnmatch("abc", "a*c"));
        assert!(fnmatch("a\nc", "a*c"));
        assert!(fnmatch("abc", "a[a-c]c"));
        assert!(!fnmatch("abc", "a[!a-c]c"));
        assert!(fnmatch("a]c", "a[]]c"));
        assert!(fnmatch("a-c", "a[a-]c"));
        assert!(fnmatch("a[c", "a[c"));
        assert!(!fnmatch("ac", "a[]c"));
        assert!(fnmatch("a^c", "a[^]c"));
        assert!(fnmatch("abcbd", "a*b?"));
        assert!(!fnmatch("ABC", "abc"));
        assert!(fnmatch("", "**"));
        assert!(!fnmatch("b", "[c-a]"));
    }
}
