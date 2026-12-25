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

//! Topic selectors of observations, evaluated over a plain table of published topics.
//!
//! A selector is a YAML tree: a list is `any` of its items, a mapping holds one condition. The combinators are
//! `all`, `any` and `not`; every other key is an atom on one published topic. The table holds one record per
//! publisher; it knows nothing of the instance tree that built it.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::rc::Rc;
use std::sync::OnceLock;

use indexmap::IndexMap;
use regex::Regex;

use crate::pyfmt;
use crate::value::Value;

pub const COMBINATORS: [&str; 3] = ["all", "any", "not"];
pub const SCOPE_ATOMS: [&str; 3] = ["within", "outputs_of", "inputs_of"];
pub const SCOPE_KINDS: [&str; 2] = ["namespace", "instance"];
pub const SIGNATURE_KEYS: [&str; 3] = ["entity", "package", "port"];
pub const ATOMS: [&str; 9] = [
    "topic",
    "message_type",
    "signature",
    "publisher",
    "within",
    "outputs_of",
    "inputs_of",
    "domain",
    "compute_unit",
];

/// `${observed topic_list}` and `${observed message_type_list}` of a multiple observer, index-paired lists;
/// `${observed topic}` and `${observed message_type}` of a single one. The pattern captures the key.
///
/// Whitespace is what Python's `\s` matches: the Unicode white space and the separators U+001C to U+001F.
pub fn observed_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| Regex::new(r"\$\{observed[\s\x1c-\x1f]+([^}]*)\}").expect("pattern"))
}

/// Substitution keys of each observer mode, in the order the modes are listed in.
pub const OBSERVED_KEYS: [(&str, [&str; 2]); 2] = [
    ("multiple", ["topic_list", "message_type_list"]),
    ("single", ["topic", "message_type"]),
];
/// Substitutions giving a list, so each is the whole value.
pub const OBSERVED_LIST_KEYS: [&str; 2] = ["topic_list", "message_type_list"];
/// Substitutions giving the observed topic names.
pub const OBSERVED_TOPIC_KEYS: [&str; 2] = ["topic_list", "topic"];

/// Substitution keys of one observer mode; None for a name that is no mode.
pub fn observed_keys(mode: &str) -> Option<&'static [&'static str]> {
    OBSERVED_KEYS
        .iter()
        .find(|(name, _)| *name == mode)
        .map(|(_, keys)| keys.as_slice())
}

/// Observer mode the `${observed ...}` keys of a node imply; None for none, "mixed" for keys of both modes.
pub fn observed_mode<S: AsRef<str>>(keys: &[S]) -> Option<&'static str> {
    let mut modes = OBSERVED_KEYS
        .iter()
        .filter(|(_, mode_keys)| keys.iter().any(|key| mode_keys.contains(&key.as_ref())))
        .map(|(mode, _)| *mode);
    match (modes.next(), modes.next()) {
        (None, _) => None,
        (Some(mode), None) => Some(mode),
        (Some(_), Some(_)) => Some("mixed"),
    }
}

/// A selector that does not parse; `path` is the YAML path of the faulty part, below the selector.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectorError {
    pub message: String,
    pub path: String,
}

impl SelectorError {
    pub fn new(message: impl Into<String>, path: impl Into<String>) -> Self {
        SelectorError {
            message: message.into(),
            path: path.into(),
        }
    }
}

impl fmt::Display for SelectorError {
    /// The message alone, without the path.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SelectorError {}

/// One publisher of a topic, as a selector sees it.
///
/// `topic` is the name in the publisher's domain; `names` gives the name in another domain, where a domain
/// bridge carries it under another one. `subscribers` are the paths of the nodes reading it. `within`,
/// `outputs_of` and `inputs_of` are the dotted references of the instances that hold the publisher, export the
/// topic through a declared output, and receive it through a declared input.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct TopicRecord {
    pub topic: String,
    pub message_type: String,
    pub node: String,
    pub port: String,
    pub entity: String,
    pub package: String,
    pub domain: String,
    pub compute_unit: String,
    pub subscribers: Vec<String>,
    pub within: BTreeSet<String>,
    pub outputs_of: BTreeSet<String>,
    pub inputs_of: BTreeSet<String>,
    pub names: Vec<(String, String)>,
}

impl TopicRecord {
    /// Record of a publisher, with every other field empty.
    pub fn new(
        topic: impl Into<String>,
        message_type: impl Into<String>,
        node: impl Into<String>,
        port: impl Into<String>,
    ) -> Self {
        TopicRecord {
            topic: topic.into(),
            message_type: message_type.into(),
            node: node.into(),
            port: port.into(),
            ..TopicRecord::default()
        }
    }

    /// Name of the topic seen from `domain`: the publisher's own name without one, None where no bridge reaches.
    pub fn name_in(&self, domain: Option<&str>) -> Option<&str> {
        match domain {
            Some(domain) if !self.domain.is_empty() && domain != self.domain => {
                // The last of several names of one domain is the one a dict of the pairs keeps.
                self.names
                    .iter()
                    .rev()
                    .find(|(name_domain, _)| name_domain == domain)
                    .map(|(_, name)| name.as_str())
            }
            _ => Some(&self.topic),
        }
    }
}

/// What a node of the selector tree is: a combinator or an atom.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SelectorKind {
    All,
    Any,
    Not,
    Topic,
    MessageType,
    Signature,
    Publisher,
    Within,
    OutputsOf,
    InputsOf,
    Domain,
    ComputeUnit,
}

impl SelectorKind {
    /// The key the kind is written with in a selector.
    pub fn as_str(self) -> &'static str {
        match self {
            SelectorKind::All => "all",
            SelectorKind::Any => "any",
            SelectorKind::Not => "not",
            SelectorKind::Topic => "topic",
            SelectorKind::MessageType => "message_type",
            SelectorKind::Signature => "signature",
            SelectorKind::Publisher => "publisher",
            SelectorKind::Within => "within",
            SelectorKind::OutputsOf => "outputs_of",
            SelectorKind::InputsOf => "inputs_of",
            SelectorKind::Domain => "domain",
            SelectorKind::ComputeUnit => "compute_unit",
        }
    }

    pub fn is_combinator(self) -> bool {
        matches!(self, SelectorKind::All | SelectorKind::Any | SelectorKind::Not)
    }

    fn of_key(key: &str) -> Option<SelectorKind> {
        Some(match key {
            "all" => SelectorKind::All,
            "any" => SelectorKind::Any,
            "not" => SelectorKind::Not,
            "topic" => SelectorKind::Topic,
            "message_type" => SelectorKind::MessageType,
            "signature" => SelectorKind::Signature,
            "publisher" => SelectorKind::Publisher,
            "within" => SelectorKind::Within,
            "outputs_of" => SelectorKind::OutputsOf,
            "inputs_of" => SelectorKind::InputsOf,
            "domain" => SelectorKind::Domain,
            "compute_unit" => SelectorKind::ComputeUnit,
            _ => return None,
        })
    }
}

impl fmt::Display for SelectorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Value of a node of the selector tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SelectorValue {
    /// A combinator has no value.
    None,
    /// Glob of `topic`, `message_type` and `publisher`.
    Text(String),
    /// Globs of `signature` by field, in the order written, and the one scope with its text of `within`,
    /// `outputs_of` and `inputs_of`.
    Fields(Vec<(String, String)>),
    /// Names of `domain` and `compute_unit`.
    Names(Vec<String>),
}

/// A node of the selector tree: a combinator over `children`, or an atom with its `value`.
///
/// `path` is the YAML path of the node below the selector root. A selector is made by `parse_selector` only,
/// so the value of a node is always the one its kind takes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selector {
    kind: SelectorKind,
    value: SelectorValue,
    children: Vec<Selector>,
    path: String,
}

impl Selector {
    fn atom(kind: SelectorKind, value: SelectorValue, path: &str) -> Selector {
        Selector {
            kind,
            value,
            children: Vec::new(),
            path: path.to_string(),
        }
    }

    fn combinator(kind: SelectorKind, children: Vec<Selector>, path: &str) -> Selector {
        Selector {
            kind,
            value: SelectorValue::None,
            children,
            path: path.to_string(),
        }
    }

    pub fn kind(&self) -> SelectorKind {
        self.kind
    }

    pub fn value(&self) -> &SelectorValue {
        &self.value
    }

    pub fn children(&self) -> &[Selector] {
        &self.children
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    /// The node as a message names it: the kind of a combinator, the kind and the value of an atom.
    pub fn describe(&self) -> String {
        if self.kind.is_combinator() {
            return self.kind.as_str().to_string();
        }
        match &self.value {
            SelectorValue::Fields(fields) => {
                let fields: Vec<String> = fields.iter().map(|(key, value)| format!("{key}: {value}")).collect();
                format!("{}: {}", self.kind, fields.join(", "))
            }
            SelectorValue::Names(names) => format!("{}: [{}]", self.kind, names.join(", ")),
            SelectorValue::Text(text) => format!("{}: {text}", self.kind),
            SelectorValue::None => format!("{}: None", self.kind),
        }
    }
}

/// Records a selector matches, and the atoms outside `not` that match no record of the table.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    pub records: Vec<Rc<TopicRecord>>,
    pub unmatched: Vec<Selector>,
}

// -------------------------------------------------------------------------
// Parsing
// -------------------------------------------------------------------------

/// Selector tree of a YAML selector; the error states the first fault.
///
/// `path` is the YAML path of `raw` below the selector root: empty for the root itself.
pub fn parse_selector(raw: &Value, path: &str) -> Result<Selector, SelectorError> {
    if let Value::List(items) = raw {
        if items.is_empty() {
            return Err(SelectorError::new("an empty list selects nothing", path));
        }
        return Ok(Selector::combinator(
            SelectorKind::Any,
            parse_conditions(items, path)?,
            path,
        ));
    }
    let (key, value) = match raw.as_map().map(|map| (map.len(), map.iter().next())) {
        Some((1, Some(pair))) => pair,
        _ => {
            return Err(SelectorError::new(
                "a condition is a mapping of one key, or a list of conditions",
                path,
            ));
        }
    };
    let child_path = format!("{path}/{}", key.py_str());
    let Some(kind) = key.as_str().and_then(SelectorKind::of_key) else {
        let conditions: Vec<&str> = COMBINATORS.iter().chain(ATOMS.iter()).copied().collect();
        return Err(SelectorError::new(
            format!(
                "unknown condition '{}'; conditions are {}",
                key.py_str(),
                pyfmt::str_list_repr(&conditions)
            ),
            child_path,
        ));
    };
    let name = kind.as_str();
    match kind {
        SelectorKind::All | SelectorKind::Any => match value {
            Value::List(items) if !items.is_empty() => {
                Ok(Selector::combinator(kind, parse_conditions(items, &child_path)?, path))
            }
            _ => Err(SelectorError::new(
                format!("'{name}' takes a list of conditions"),
                child_path,
            )),
        },
        SelectorKind::Not => Ok(Selector::combinator(
            kind,
            vec![parse_selector(value, &child_path)?],
            path,
        )),
        SelectorKind::Topic | SelectorKind::MessageType | SelectorKind::Publisher => Ok(Selector::atom(
            kind,
            SelectorValue::Text(text(value, name, &child_path)?),
            path,
        )),
        SelectorKind::Signature => {
            let fields = value.as_map().filter(|map| {
                !map.is_empty()
                    && map
                        .keys()
                        .all(|field| field.as_str().is_some_and(|f| SIGNATURE_KEYS.contains(&f)))
            });
            let Some(fields) = fields else {
                return Err(SelectorError::new(
                    format!(
                        "'signature' takes one or more of {}",
                        pyfmt::str_list_repr(&SIGNATURE_KEYS)
                    ),
                    child_path,
                ));
            };
            let mut globs = Vec::with_capacity(fields.len());
            for (field, glob) in fields.str_items() {
                globs.push((field.to_string(), text(glob, field, &format!("{child_path}/{field}"))?));
            }
            Ok(Selector::atom(kind, SelectorValue::Fields(globs), path))
        }
        SelectorKind::Within | SelectorKind::OutputsOf | SelectorKind::InputsOf => {
            let scope = value
                .as_map()
                .filter(|map| map.len() == 1)
                .and_then(|map| map.str_items().next());
            let Some((scope, scope_text)) = scope.filter(|(scope, _)| SCOPE_KINDS.contains(scope)) else {
                return Err(SelectorError::new(
                    format!("'{name}' takes one of {}", pyfmt::str_list_repr(&SCOPE_KINDS)),
                    child_path,
                ));
            };
            let scope_path = format!("{child_path}/{scope}");
            let mut scope_text = text(scope_text, scope, &scope_path)?;
            if scope == "namespace" {
                scope_text = namespace(&scope_text, &scope_path)?;
            }
            Ok(Selector::atom(
                kind,
                SelectorValue::Fields(vec![(scope.to_string(), scope_text)]),
                path,
            ))
        }
        SelectorKind::Domain | SelectorKind::ComputeUnit => {
            let names = match value {
                Value::List(names) => names.as_slice(),
                single => std::slice::from_ref(single),
            };
            if names.is_empty() {
                return Err(SelectorError::new(
                    format!("'{name}' takes a name or a list of names"),
                    child_path,
                ));
            }
            let names = names
                .iter()
                .map(|n| text(n, name, &child_path))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Selector::atom(kind, SelectorValue::Names(names), path))
        }
    }
}

fn parse_conditions(items: &[Value], path: &str) -> Result<Vec<Selector>, SelectorError> {
    items
        .iter()
        .enumerate()
        .map(|(index, item)| parse_selector(item, &format!("{path}/{index}")))
        .collect()
}

fn text(value: &Value, key: &str, path: &str) -> Result<String, SelectorError> {
    match value {
        Value::Str(text) if !text.is_empty() => Ok(text.clone()),
        _ => Err(SelectorError::new(format!("'{key}' takes a non-empty string"), path)),
    }
}

fn namespace(text: &str, path: &str) -> Result<String, SelectorError> {
    if !text.starts_with('/') {
        return Err(SelectorError::new(
            format!("namespace '{text}' is no absolute path"),
            path,
        ));
    }
    let segments: Vec<&str> = text.split('/').filter(|segment| !segment.is_empty()).collect();
    Ok(format!("/{}", segments.join("/")))
}

/// Atoms of the tree with whether a `not` holds them.
pub fn atoms(selector: &Selector, negated: bool) -> Vec<(&Selector, bool)> {
    if selector.kind.is_combinator() {
        let inner = negated || selector.kind == SelectorKind::Not;
        return selector.children.iter().flat_map(|child| atoms(child, inner)).collect();
    }
    vec![(selector, negated)]
}

// -------------------------------------------------------------------------
// Globs
// -------------------------------------------------------------------------

/// One part of a glob.
#[derive(Clone, Debug, PartialEq, Eq)]
enum GlobPart {
    /// `**` between two separators, or at the start before one: any levels with their separator, or none.
    Levels,
    /// `**` elsewhere: any text of one line.
    Deep,
    /// `*`: any text within one level.
    Star,
    /// `?`: one character of a level.
    One,
    Literal(char),
}

/// A compiled glob.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Glob {
    parts: Vec<GlobPart>,
    separator: Vec<char>,
    regex: String,
}

/// `re.escape` of one character.
fn regex_escape(c: char, out: &mut String) {
    if "()[]{}?*+-|^$\\.&~# \t\n\r\u{b}\u{c}".contains(c) {
        out.push('\\');
    }
    out.push(c);
}

/// `chars[start..end]` as Python slices a string: an index below zero counts from the end.
fn slice(chars: &[char], start: isize, end: isize) -> &[char] {
    let len = chars.len() as isize;
    let clamp = |index: isize| if index < 0 { (index + len).max(0) } else { index.min(len) } as usize;
    let (start, end) = (clamp(start), clamp(end));
    if start < end {
        &chars[start..end]
    } else {
        &[]
    }
}

/// Glob of a pattern: `**` any depth, `*` any text within one level, `?` one character of a level.
///
/// A level ends at `separator`, which is not empty.
pub fn compile_glob(pattern: &str, separator: &str) -> Glob {
    let pattern: Vec<char> = pattern.chars().collect();
    let separator: Vec<char> = separator.chars().collect();
    let sep_len = separator.len() as isize;
    let mut sep = String::new();
    separator.iter().for_each(|c| regex_escape(*c, &mut sep));
    let mut parts = Vec::new();
    let mut regex = String::new();
    let mut idx = 0usize;
    while idx < pattern.len() {
        let at = idx as isize;
        if pattern[idx..].starts_with(&['*', '*']) {
            let follows = slice(&pattern, at + 2, at + 2 + sep_len) == separator.as_slice();
            let precedes = idx == 0 || slice(&pattern, at - sep_len, at) == separator.as_slice();
            if follows && precedes {
                // `a/**/b` matches `a/b` as well
                parts.push(GlobPart::Levels);
                regex.push_str(&format!("(?:.*{sep})?"));
                idx += 2 + separator.len();
            } else {
                parts.push(GlobPart::Deep);
                regex.push_str(".*");
                idx += 2;
            }
        } else if pattern[idx] == '*' {
            parts.push(GlobPart::Star);
            regex.push_str(&format!("[^{sep}]*"));
            idx += 1;
        } else if pattern[idx] == '?' {
            parts.push(GlobPart::One);
            regex.push_str(&format!("[^{sep}]"));
            idx += 1;
        } else {
            parts.push(GlobPart::Literal(pattern[idx]));
            regex_escape(pattern[idx], &mut regex);
            idx += 1;
        }
    }
    Glob {
        parts,
        separator,
        regex,
    }
}

impl Glob {
    /// The glob as a regular expression in the syntax of Python's `re`.
    pub fn pattern(&self) -> &str {
        &self.regex
    }

    /// Whether the glob matches the whole of `text`.
    pub fn fullmatch(&self, text: &str) -> bool {
        // The characters a glob starts and ends with start and end every text it matches.
        let literal = |part: &GlobPart| match part {
            GlobPart::Literal(c) => Some(*c),
            _ => None,
        };
        let (mut first, mut last) = (text.chars(), text.chars().rev());
        if self.parts.iter().map_while(literal).any(|c| first.next() != Some(c))
            || self
                .parts
                .iter()
                .rev()
                .map_while(literal)
                .any(|c| last.next() != Some(c))
        {
            return false;
        }
        let text: Vec<char> = text.chars().collect();
        let end = text.len();
        let in_level = |index: usize| !self.separator.contains(&text[index]);
        // `tail[i]`: the parts after the current one match the text from its character `i` to its end.
        let mut tail = vec![false; end + 1];
        tail[end] = true;
        // `matched[i]`: the same from the current part on; every part writes the whole of it.
        let mut matched = vec![false; end + 1];
        for part in self.parts.iter().rev() {
            match part {
                GlobPart::Literal(c) => {
                    matched[end] = false;
                    for index in 0..end {
                        matched[index] = text[index] == *c && tail[index + 1];
                    }
                }
                GlobPart::One => {
                    matched[end] = false;
                    for index in 0..end {
                        matched[index] = in_level(index) && tail[index + 1];
                    }
                }
                GlobPart::Star => {
                    matched[end] = tail[end];
                    for index in (0..end).rev() {
                        matched[index] = tail[index] || (in_level(index) && matched[index + 1]);
                    }
                }
                GlobPart::Deep => {
                    // As `.` of a regular expression, `**` stays on one line.
                    matched[end] = tail[end];
                    for index in (0..end).rev() {
                        matched[index] = tail[index] || (text[index] != '\n' && matched[index + 1]);
                    }
                }
                GlobPart::Levels => {
                    // `through`: text of one line and a separator lead from the character to a match of the tail.
                    let mut through = false;
                    for index in (0..=end).rev() {
                        let after = index + self.separator.len();
                        let at_separator = after <= end && text[index..after] == self.separator[..] && tail[after];
                        through = at_separator || (index < end && text[index] != '\n' && through);
                        matched[index] = tail[index] || through;
                    }
                }
            }
            std::mem::swap(&mut tail, &mut matched);
        }
        tail[0]
    }
}

/// Whether a glob matches the whole of `text`, with `separator` between the levels.
pub fn glob_match(pattern: &str, text: &str, separator: &str) -> bool {
    thread_local! {
        /// The globs compiled so far, by pattern and separator.
        static COMPILED: RefCell<HashMap<(String, String), Rc<Glob>>> = RefCell::new(HashMap::new());
    }
    let glob = COMPILED.with(|compiled| {
        let mut compiled = compiled.borrow_mut();
        let key = (pattern.to_string(), separator.to_string());
        Rc::clone(
            compiled
                .entry(key)
                .or_insert_with(|| Rc::new(compile_glob(pattern, separator))),
        )
    });
    glob.fullmatch(text)
}

fn inside(path: &str, namespace: &str) -> bool {
    namespace == "/" || path == namespace || path.strip_prefix(namespace).is_some_and(|rest| rest.starts_with('/'))
}

// -------------------------------------------------------------------------
// Evaluation
// -------------------------------------------------------------------------

/// Entity name without the `.node` suffix of its reference.
fn entity(name: &str) -> &str {
    name.strip_suffix(".node").unwrap_or(name)
}

fn atom_matches(atom: &Selector, record: &TopicRecord, domain: Option<&str>) -> bool {
    match (atom.kind, &atom.value) {
        (SelectorKind::Topic, SelectorValue::Text(glob)) => {
            record.name_in(domain).is_some_and(|name| glob_match(glob, name, "/"))
        }
        (SelectorKind::MessageType, SelectorValue::Text(glob)) => glob_match(glob, &record.message_type, "/"),
        (SelectorKind::Publisher, SelectorValue::Text(glob)) => glob_match(glob, &record.node, "/"),
        (SelectorKind::Signature, SelectorValue::Fields(fields)) => {
            fields.iter().all(|(key, glob)| match key.as_str() {
                "entity" => glob_match(entity(glob), entity(&record.entity), "\0"),
                "package" => glob_match(glob, &record.package, "\0"),
                "port" => glob_match(glob, &record.port, "\0"),
                _ => false,
            })
        }
        (SelectorKind::Domain, SelectorValue::Names(names)) => names.contains(&record.domain),
        (SelectorKind::ComputeUnit, SelectorValue::Names(names)) => names.contains(&record.compute_unit),
        (SelectorKind::Within | SelectorKind::OutputsOf | SelectorKind::InputsOf, SelectorValue::Fields(fields)) => {
            let Some((scope, text)) = fields.first() else {
                return false;
            };
            if scope == "instance" {
                let references = match atom.kind {
                    SelectorKind::Within => &record.within,
                    SelectorKind::OutputsOf => &record.outputs_of,
                    _ => &record.inputs_of,
                };
                return references.iter().any(|reference| glob_match(text, reference, "."));
            }
            let published_inside = inside(&record.node, text);
            let mut read_inside = record.subscribers.iter().map(|path| inside(path, text));
            match atom.kind {
                SelectorKind::Within => published_inside,
                SelectorKind::OutputsOf => published_inside && !read_inside.all(|read| read),
                _ => !published_inside && read_inside.any(|read| read),
            }
        }
        // No node made by `parse_selector` is a combinator here or holds the value of another kind.
        _ => false,
    }
}

/// Whether `record`, seen from `domain`, meets the selector.
pub fn matches(selector: &Selector, record: &TopicRecord, domain: Option<&str>) -> bool {
    match selector.kind {
        SelectorKind::All => selector.children.iter().all(|child| matches(child, record, domain)),
        SelectorKind::Any => selector.children.iter().any(|child| matches(child, record, domain)),
        SelectorKind::Not => !selector
            .children
            .first()
            .is_some_and(|child| matches(child, record, domain)),
        _ => atom_matches(selector, record, domain),
    }
}

/// Records the selector matches, in table order, and its atoms outside `not` matching no record.
///
/// The records of the selection are the ones of the table, shared.
pub fn evaluate(selector: &Selector, records: &[Rc<TopicRecord>], domain: Option<&str>) -> Selection {
    let mut selection = Selection {
        records: records
            .iter()
            .filter(|record| matches(selector, record, domain))
            .cloned()
            .collect(),
        unmatched: Vec::new(),
    };
    for (atom, negated) in atoms(selector, false) {
        if !negated && !records.iter().any(|record| atom_matches(atom, record, domain)) {
            selection.unmatched.push(atom.clone());
        }
    }
    selection
}

/// Records grouped by the topic name seen from `domain`, names sorted.
pub fn topics_by_name(records: &[Rc<TopicRecord>], domain: Option<&str>) -> IndexMap<String, Vec<Rc<TopicRecord>>> {
    let mut grouped: IndexMap<String, Vec<Rc<TopicRecord>>> = IndexMap::new();
    for record in records {
        let name = record
            .name_in(domain)
            .filter(|name| !name.is_empty())
            .unwrap_or(&record.topic);
        grouped.entry(name.to_string()).or_default().push(Rc::clone(record));
    }
    grouped.sort_keys();
    grouped
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{vlist, vmap};

    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    fn table() -> Vec<Rc<TopicRecord>> {
        vec![
            Rc::new(TopicRecord {
                entity: "Tracker".to_string(),
                package: "perception_pkg".to_string(),
                domain: "main".to_string(),
                compute_unit: "main_ecu".to_string(),
                subscribers: vec!["/planner".to_string()],
                within: set(&["perception", "perception.tracker"]),
                outputs_of: set(&["perception", "perception.tracker"]),
                ..TopicRecord::new(
                    "/perception/tracks",
                    "std_msgs/msg/String",
                    "/perception/tracker",
                    "tracks",
                )
            }),
            Rc::new(TopicRecord {
                entity: "Detector".to_string(),
                domain: "main".to_string(),
                compute_unit: "main_ecu".to_string(),
                subscribers: vec!["/perception/tracker".to_string()],
                within: set(&["perception", "perception.detector"]),
                outputs_of: set(&["perception.detector"]),
                inputs_of: set(&["perception.tracker"]),
                ..TopicRecord::new(
                    "/perception/objects",
                    "std_msgs/msg/String",
                    "/perception/detector",
                    "objects",
                )
            }),
            Rc::new(TopicRecord {
                entity: "Detector".to_string(),
                domain: "main".to_string(),
                ..TopicRecord::new(
                    "/perception/detector/image/cuda",
                    "sensor_msgs/msg/Image",
                    "/perception/detector",
                    "image",
                )
            }),
            Rc::new(TopicRecord {
                entity: "Lidar".to_string(),
                domain: "sub".to_string(),
                compute_unit: "sub_ecu".to_string(),
                subscribers: vec!["/perception/detector".to_string()],
                within: set(&["lidar"]),
                outputs_of: set(&["lidar"]),
                inputs_of: set(&["perception", "perception.detector"]),
                names: vec![("main".to_string(), "/sub/lidar/points".to_string())],
                ..TopicRecord::new("/lidar/points", "sensor_msgs/msg/PointCloud2", "/lidar", "points")
            }),
        ]
    }

    fn topics_in(raw: Value, domain: &str) -> Vec<Option<String>> {
        let selector = parse_selector(&raw, "").expect("selector");
        let selection = evaluate(&selector, &table(), Some(domain));
        selection
            .records
            .iter()
            .map(|record| record.name_in(Some(domain)).map(str::to_string))
            .collect()
    }

    fn topics(raw: Value) -> Vec<String> {
        topics_in(raw, "main")
            .into_iter()
            .map(|name| name.expect("name"))
            .collect()
    }

    #[test]
    fn test_glob() {
        for (pattern, text, expected) in [
            ("/perception/*", "/perception/tracks", true),
            ("/perception/*", "/perception/detector/image", false),
            ("/perception/**", "/perception/detector/image", true),
            ("**/cuda", "/perception/detector/image/cuda", true),
            ("/perception/**/cuda", "/perception/cuda", true),
            ("/perception/tr*", "/perception/tracks", true),
            ("sensor_msgs/msg/*", "sensor_msgs/msg/Image", true),
        ] {
            assert_eq!(glob_match(pattern, text, "/"), expected, "{pattern} {text}");
        }
        assert_eq!(compile_glob("/a.b/**/c*?", "/").pattern(), r"/a\.b/(?:.*/)?c[^/]*[^/]");
        assert_eq!(compile_glob("**a**", ".").pattern(), r".*a.*");
        assert!(!glob_match("**", "a\nb", "/"));
        assert!(glob_match("*", "a\nb", "/"));
    }

    #[test]
    fn test_combinators_and_atoms() {
        assert_eq!(
            topics(vmap! {"topic" => "/perception/*"}),
            ["/perception/tracks", "/perception/objects"]
        );
        assert_eq!(
            topics(vlist![
                vmap! {"topic" => "/perception/tracks"},
                vmap! {"message_type" => "sensor_msgs/**"}
            ]),
            [
                "/perception/tracks",
                "/perception/detector/image/cuda",
                "/sub/lidar/points"
            ]
        );
        assert_eq!(
            topics(vmap! {"all" => vlist![
                vmap! {"within" => vmap! {"namespace" => "/perception"}},
                vmap! {"not" => vmap! {"topic" => "**/cuda"}},
            ]}),
            ["/perception/tracks", "/perception/objects"]
        );
        assert_eq!(
            topics(vmap! {"signature" => vmap! {"entity" => "Detector.node", "port" => "obj*"}}),
            ["/perception/objects"]
        );
        assert_eq!(
            topics(vmap! {"publisher" => "/perception/*"}),
            [
                "/perception/tracks",
                "/perception/objects",
                "/perception/detector/image/cuda"
            ]
        );
        assert_eq!(topics(vmap! {"domain" => "sub"}), ["/sub/lidar/points"]);
        assert_eq!(
            topics(vmap! {"compute_unit" => vlist!["sub_ecu"]}),
            ["/sub/lidar/points"]
        );
    }

    #[test]
    fn test_topic_names_follow_the_domain_of_the_observer() {
        assert_eq!(topics(vmap! {"topic" => "/sub/lidar/points"}), ["/sub/lidar/points"]);
        assert_eq!(
            topics_in(vmap! {"topic" => "/lidar/points"}, "sub"),
            [Some("/lidar/points".to_string())]
        );
        assert!(topics(vmap! {"topic" => "/lidar/points"}).is_empty());
    }

    #[test]
    fn test_topic_names_reach_no_domain_without_a_bridge() {
        assert!(topics_in(vmap! {"topic" => "/**"}, "other").is_empty());
        assert_eq!(topics_in(vmap! {"domain" => "sub"}, "other"), [None]);
    }

    #[test]
    fn test_namespace_scopes_derive_from_the_graph() {
        // Published inside and read outside; an unread output is no output.
        assert_eq!(
            topics(vmap! {"outputs_of" => vmap! {"namespace" => "/perception"}}),
            ["/perception/tracks"]
        );
        assert_eq!(
            topics(vmap! {"inputs_of" => vmap! {"namespace" => "/perception"}}),
            ["/sub/lidar/points"]
        );
        assert_eq!(
            topics(vmap! {"inputs_of" => vmap! {"namespace" => "/perception/tracker"}}),
            ["/perception/objects"]
        );
    }

    #[test]
    fn test_instance_scopes_follow_the_declared_ports() {
        assert_eq!(
            topics(vmap! {"outputs_of" => vmap! {"instance" => "perception"}}),
            ["/perception/tracks"]
        );
        assert_eq!(
            topics(vmap! {"inputs_of" => vmap! {"instance" => "perception.*"}}),
            ["/perception/objects", "/sub/lidar/points"]
        );
        assert_eq!(
            topics(vmap! {"within" => vmap! {"instance" => "perception.detector"}}),
            ["/perception/objects"]
        );
    }

    #[test]
    fn test_unmatched_atoms_outside_not_are_reported() {
        let raw = vmap! {"all" => vlist![
            vmap! {"topic" => "/nothing/*"},
            vmap! {"not" => vmap! {"topic" => "/neither"}},
            vmap! {"domain" => "main"},
        ]};
        let selection = evaluate(&parse_selector(&raw, "").expect("selector"), &table(), Some("main"));
        assert!(selection.records.is_empty());
        let described: Vec<String> = selection.unmatched.iter().map(Selector::describe).collect();
        assert_eq!(described, ["topic: /nothing/*"]);
        assert_eq!(selection.unmatched[0].path(), "/all/0");
    }

    #[test]
    fn test_selector_faults_carry_their_path() {
        for (raw, path) in [
            (vmap! {"topic" => "/a", "publisher" => "/b"}, ""),
            (vmap! {"topics" => "/a"}, "/topics"),
            (
                vmap! {"all" => vlist![vmap! {"within" => vmap! {"namespace" => "perception"}}]},
                "/all/0/within/namespace",
            ),
            (vmap! {"any" => vlist![]}, "/any"),
            (vmap! {"signature" => vmap! {"name" => "x"}}, "/signature"),
            (vlist![], ""),
        ] {
            assert_eq!(parse_selector(&raw, "").unwrap_err().path, path, "{}", raw.py_repr());
        }
    }

    #[test]
    fn faults_are_stated_as_python_states_them() {
        let message = |raw: Value| parse_selector(&raw, "").unwrap_err().to_string();
        assert_eq!(message(vlist![]), "an empty list selects nothing");
        assert_eq!(
            message(Value::from("x")),
            "a condition is a mapping of one key, or a list of conditions"
        );
        assert_eq!(message(vmap! {"all" => "x"}), "'all' takes a list of conditions");
        assert_eq!(message(vmap! {"topic" => ""}), "'topic' takes a non-empty string");
        assert_eq!(
            message(vmap! {"signature" => vmap! {"name" => "x"}}),
            "'signature' takes one or more of ['entity', 'package', 'port']"
        );
        assert_eq!(
            message(vmap! {"within" => "x"}),
            "'within' takes one of ['namespace', 'instance']"
        );
        assert_eq!(
            message(vmap! {"within" => vmap! {"namespace" => "a/b"}}),
            "namespace 'a/b' is no absolute path"
        );
        assert_eq!(
            message(vmap! {"domain" => vlist![]}),
            "'domain' takes a name or a list of names"
        );
        assert_eq!(
            message(vmap! {Value::Null => 1i64}),
            "unknown condition 'None'; conditions are ['all', 'any', 'not', 'topic', 'message_type', 'signature', \
             'publisher', 'within', 'outputs_of', 'inputs_of', 'domain', 'compute_unit']"
        );
        assert_eq!(
            parse_selector(&vmap! {Value::Bool(true) => 1i64}, "/select")
                .unwrap_err()
                .path,
            "/select/True"
        );
    }

    #[test]
    fn nodes_describe_themselves() {
        let parse = |raw: Value| parse_selector(&raw, "").expect("selector");
        let scope = parse(vmap! {"within" => vmap! {"namespace" => "//a//b/"}});
        assert_eq!(scope.describe(), "within: namespace: /a/b");
        assert_eq!(scope.kind(), SelectorKind::Within);
        let signature = parse(vmap! {"signature" => vmap! {"port" => "p*", "entity" => "E.node"}});
        assert_eq!(signature.describe(), "signature: port: p*, entity: E.node");
        assert_eq!(parse(vmap! {"domain" => vlist!["a", "b"]}).describe(), "domain: [a, b]");
        assert_eq!(
            parse(vmap! {"compute_unit" => "main_ecu"}).describe(),
            "compute_unit: [main_ecu]"
        );
        let tree = parse(vlist![
            vmap! {"not" => vmap! {"topic" => "/a"}},
            vmap! {"domain" => "x"}
        ]);
        assert_eq!(tree.describe(), "any");
        assert_eq!(tree.children()[0].describe(), "not");
        let listed: Vec<(&str, bool)> = atoms(&tree, false)
            .iter()
            .map(|(atom, negated)| (atom.path(), *negated))
            .collect();
        assert_eq!(listed, [("/0/not", true), ("/1", false)]);
    }

    #[test]
    fn observer_modes_follow_the_keys() {
        assert_eq!(observed_mode::<&str>(&[]), None);
        assert_eq!(observed_mode(&["other"]), None);
        assert_eq!(observed_mode(&["topic_list", "message_type_list"]), Some("multiple"));
        assert_eq!(observed_mode(&["message_type"]), Some("single"));
        assert_eq!(observed_mode(&["topic", "topic_list"]), Some("mixed"));
        assert_eq!(observed_keys("single"), Some(&["topic", "message_type"][..]));
        assert_eq!(observed_keys("mixed"), None);
        let keys: Vec<&str> = observed_pattern()
            .captures_iter("${observed topic_list} ${observed  message_type }")
            .filter_map(|c| c.get(1))
            .map(|m| m.as_str())
            .collect();
        assert_eq!(keys, ["topic_list", "message_type "]);
    }

    #[test]
    fn records_are_grouped_by_the_name_a_domain_sees() {
        let table = table();
        let grouped = topics_by_name(&table, Some("main"));
        let names: Vec<&str> = grouped.keys().map(String::as_str).collect();
        assert_eq!(
            names,
            [
                "/perception/detector/image/cuda",
                "/perception/objects",
                "/perception/tracks",
                "/sub/lidar/points"
            ]
        );
        assert!(Rc::ptr_eq(&grouped["/sub/lidar/points"][0], &table[3]));
        // Where no bridge reaches, a record is listed under the name of its own domain.
        assert!(topics_by_name(&table, Some("other")).contains_key("/lidar/points"));
    }
}
