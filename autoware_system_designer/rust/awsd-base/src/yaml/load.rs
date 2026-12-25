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

//! Reading one YAML document into a `Value`, with the place of each node.
//!
//! The node tree, the tags and the values are made the way PyYAML's composer, resolver and safe constructor
//! make them.

use std::collections::HashMap;
use std::sync::OnceLock;

use regex::Regex;

use super::parser::{EventKind, Parser};
use super::resolver::{resolve_plain, ScalarTag};
use super::scanner::Pos;
use super::{Flavor, YamlError};
use crate::pyfmt;
use crate::source::{json_pointer_escape, Mark, SourceMap};
use crate::value::{Map, Value};

const CORE_PREFIX: &str = "tag:yaml.org,2002:";

/// What a tag makes of a node.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Tag {
    Scalar(ScalarTag),
    Seq,
    Map,
    /// A tag of YAML whose Python type a `Value` has no counterpart for.
    Unsupported(String),
    /// A tag the safe loader has no constructor for.
    Undefined(String),
}

impl Tag {
    fn of(name: &str) -> Tag {
        match name.strip_prefix(CORE_PREFIX) {
            Some("null") => Tag::Scalar(ScalarTag::Null),
            Some("bool") => Tag::Scalar(ScalarTag::Bool),
            Some("int") => Tag::Scalar(ScalarTag::Int),
            Some("float") => Tag::Scalar(ScalarTag::Float),
            Some("str") => Tag::Scalar(ScalarTag::Str),
            Some("timestamp") => Tag::Scalar(ScalarTag::Timestamp),
            Some("merge") => Tag::Scalar(ScalarTag::Merge),
            Some("value") => Tag::Scalar(ScalarTag::Value),
            Some("yaml") => Tag::Scalar(ScalarTag::Yaml),
            Some("seq") => Tag::Seq,
            Some("map") => Tag::Map,
            Some("binary" | "set" | "omap" | "pairs") => Tag::Unsupported(name.to_string()),
            _ => Tag::Undefined(name.to_string()),
        }
    }
}

#[derive(Clone, Debug)]
enum NodeKind {
    Scalar(String),
    Sequence(Vec<usize>),
    Mapping(Vec<(usize, usize)>),
}

impl NodeKind {
    /// Name of the kind in a message, as PyYAML's `Node.id`.
    fn id(&self) -> &'static str {
        match self {
            NodeKind::Scalar(_) => "scalar",
            NodeKind::Sequence(_) => "sequence",
            NodeKind::Mapping(_) => "mapping",
        }
    }
}

/// Node of the tree as written: an alias is the node of its anchor.
#[derive(Clone, Debug)]
struct Node {
    start: Pos,
    tag: Tag,
    kind: NodeKind,
}

struct Composer {
    parser: Parser,
    flavor: Flavor,
    nodes: Vec<Node>,
    anchors: HashMap<String, usize>,
    /// Collections open around the node being read.
    depth: usize,
}

/// Collections that may lie one in another. No file of the builder comes near it; the limit keeps a document
/// of brackets alone from using up the stack, where Python raises `RecursionError` or crashes.
const MAX_DEPTH: usize = 200;

fn stream_ended() -> YamlError {
    YamlError::new("unexpected end of the event stream")
}

impl Composer {
    fn new(parser: Parser, flavor: Flavor) -> Self {
        Composer {
            parser,
            flavor,
            nodes: Vec::new(),
            anchors: HashMap::new(),
            depth: 0,
        }
    }

    fn error(&self, context: Option<(&str, Pos)>, problem: &str, mark: Pos) -> YamlError {
        YamlError::marked(
            self.parser.buffer(),
            context.map(|c| c.0),
            context.map(|c| c.1),
            problem,
            mark,
        )
    }

    fn at_stream_end(&mut self) -> Result<bool, YamlError> {
        Ok(matches!(
            self.parser.peek_event()?.map(|e| &e.kind),
            Some(EventKind::StreamEnd) | None
        ))
    }

    /// Root node of the single document of the stream; None for a stream without a document.
    fn get_single_node(&mut self) -> Result<Option<usize>, YamlError> {
        self.parser.get_event()?;
        let mut document = None;
        if !self.at_stream_end()? {
            self.parser.get_event()?;
            document = Some(self.compose_node()?);
            self.parser.get_event()?;
            self.anchors.clear();
        }
        if !self.at_stream_end()? {
            let event = self.parser.get_event()?.ok_or_else(stream_ended)?;
            let first = document.map(|node| self.nodes[node].start).unwrap_or_default();
            return Err(self.error(
                Some(("expected a single document in the stream", first)),
                "but found another document",
                event.start,
            ));
        }
        Ok(document)
    }

    fn push(&mut self, start: Pos, tag: Tag, kind: NodeKind, anchor: Option<String>) -> usize {
        let index = self.nodes.len();
        self.nodes.push(Node { start, tag, kind });
        if let Some(anchor) = anchor {
            self.anchors.insert(anchor, index);
        }
        index
    }

    fn check_anchor(&self, anchor: &Option<String>, start: Pos) -> Result<(), YamlError> {
        if let Some(first) = anchor
            .as_ref()
            .and_then(|name| self.anchors.get(name).map(|node| (name, *node)))
        {
            let context = format!("found duplicate anchor {}; first occurrence", pyfmt::str_repr(first.0));
            return Err(self.error(Some((&context, self.nodes[first.1].start)), "second occurrence", start));
        }
        Ok(())
    }

    fn compose_node(&mut self) -> Result<usize, YamlError> {
        let event = self.parser.get_event()?.ok_or_else(stream_ended)?;
        let start = event.start;
        if self.depth >= MAX_DEPTH
            && matches!(
                event.kind,
                EventKind::SequenceStart { .. } | EventKind::MappingStart { .. }
            )
        {
            let problem = format!("found collections nested more than {MAX_DEPTH} deep");
            return Err(self.error(None, &problem, start));
        }
        match event.kind {
            EventKind::Alias(anchor) => match self.anchors.get(&anchor) {
                Some(node) => Ok(*node),
                None => {
                    let problem = format!("found undefined alias {}", pyfmt::str_repr(&anchor));
                    Err(self.error(None, &problem, start))
                }
            },
            EventKind::Scalar {
                anchor,
                tag,
                plain_implicit,
                value,
            } => {
                self.check_anchor(&anchor, start)?;
                let tag = match tag.as_deref() {
                    None | Some("!") if plain_implicit => {
                        Tag::Scalar(resolve_plain(&value, self.flavor == Flavor::Design))
                    }
                    None | Some("!") => Tag::Scalar(ScalarTag::Str),
                    Some(name) => Tag::of(name),
                };
                Ok(self.push(start, tag, NodeKind::Scalar(value), anchor))
            }
            EventKind::SequenceStart { anchor, tag } => {
                self.check_anchor(&anchor, start)?;
                let tag = match tag.as_deref() {
                    None | Some("!") => Tag::Seq,
                    Some(name) => Tag::of(name),
                };
                // A collection is known under its anchor before its children are read, as in PyYAML.
                let index = self.push(start, tag, NodeKind::Sequence(Vec::new()), anchor);
                self.depth += 1;
                while !matches!(
                    self.parser.peek_event()?.map(|e| &e.kind),
                    Some(EventKind::SequenceEnd) | None
                ) {
                    let item = self.compose_node()?;
                    if let NodeKind::Sequence(items) = &mut self.nodes[index].kind {
                        items.push(item);
                    }
                }
                self.parser.get_event()?;
                self.depth -= 1;
                Ok(index)
            }
            EventKind::MappingStart { anchor, tag } => {
                self.check_anchor(&anchor, start)?;
                let tag = match tag.as_deref() {
                    None | Some("!") => Tag::Map,
                    Some(name) => Tag::of(name),
                };
                let index = self.push(start, tag, NodeKind::Mapping(Vec::new()), anchor);
                self.depth += 1;
                while !matches!(
                    self.parser.peek_event()?.map(|e| &e.kind),
                    Some(EventKind::MappingEnd) | None
                ) {
                    let key = self.compose_node()?;
                    let value = self.compose_node()?;
                    if let NodeKind::Mapping(pairs) = &mut self.nodes[index].kind {
                        pairs.push((key, value));
                    }
                }
                self.parser.get_event()?;
                self.depth -= 1;
                Ok(index)
            }
            other => Err(self.error(None, &format!("expected a node, but found {other:?}"), start)),
        }
    }
}

/// Makes values of the nodes of a composed tree.
struct Constructor<'a> {
    buffer: &'a [char],
    nodes: Vec<Node>,
    /// Nodes being made; an alias to one of them is a structure that holds itself.
    open: Vec<bool>,
}

const HOLDS_ITSELF: &str = "found a structure that holds itself, which has no value here";

impl Constructor<'_> {
    fn error(&self, context: Option<(&str, Pos)>, problem: &str, mark: Pos) -> YamlError {
        YamlError::marked(self.buffer, context.map(|c| c.0), context.map(|c| c.1), problem, mark)
    }

    fn mapping_pairs(&self, node: usize) -> &[(usize, usize)] {
        match &self.nodes[node].kind {
            NodeKind::Mapping(pairs) => pairs,
            _ => &[],
        }
    }

    /// Replace the merge keys of a mapping by the pairs they name, in place and ahead of its own pairs.
    ///
    /// The tree is changed as `SafeConstructor.flatten_mapping` changes it, a merge key being taken out before
    /// what it names is read: a mapping reached through several aliases is flattened once, and one that merges
    /// itself merges nothing.
    fn flatten_mapping(&mut self, node: usize) -> Result<(), YamlError> {
        let start = self.nodes[node].start;
        let mut merged: Vec<(usize, usize)> = Vec::new();
        let mut index = 0;
        loop {
            let Some((key, value)) = self.mapping_pairs(node).get(index).copied() else {
                break;
            };
            if self.nodes[key].tag == Tag::Scalar(ScalarTag::Merge) {
                if let NodeKind::Mapping(pairs) = &mut self.nodes[node].kind {
                    pairs.remove(index);
                }
                match self.nodes[value].kind.clone() {
                    NodeKind::Mapping(_) => {
                        self.flatten_mapping(value)?;
                        merged.extend(self.mapping_pairs(value));
                    }
                    NodeKind::Sequence(items) => {
                        for item in &items {
                            if !matches!(self.nodes[*item].kind, NodeKind::Mapping(_)) {
                                let problem = format!(
                                    "expected a mapping for merging, but found {}",
                                    self.nodes[*item].kind.id()
                                );
                                let context = Some(("while constructing a mapping", start));
                                return Err(self.error(context, &problem, self.nodes[*item].start));
                            }
                            self.flatten_mapping(*item)?;
                        }
                        // An earlier mapping of the list wins: it is merged last.
                        for item in items.iter().rev() {
                            merged.extend(self.mapping_pairs(*item));
                        }
                    }
                    NodeKind::Scalar(_) => {
                        let problem = "expected a mapping or list of mappings for merging, but found scalar";
                        let context = Some(("while constructing a mapping", start));
                        return Err(self.error(context, problem, self.nodes[value].start));
                    }
                }
            } else {
                if self.nodes[key].tag == Tag::Scalar(ScalarTag::Value) {
                    self.nodes[key].tag = Tag::Scalar(ScalarTag::Str);
                }
                index += 1;
            }
        }
        if !merged.is_empty() {
            merged.extend(self.mapping_pairs(node));
            self.nodes[node].kind = NodeKind::Mapping(merged);
        }
        Ok(())
    }

    fn construct(&mut self, node: usize) -> Result<Value, YamlError> {
        let start = self.nodes[node].start;
        if self.open[node] {
            return Err(self.error(None, HOLDS_ITSELF, start));
        }
        let expected = |kind: &str, found: &NodeKind| format!("expected a {kind} node, but found {}", found.id());
        match (self.nodes[node].tag.clone(), &self.nodes[node].kind) {
            (Tag::Undefined(name), _) => Err(self.undefined_tag(&name, start)),
            (Tag::Unsupported(name), _) => {
                let problem = format!("found the tag {}, which has no value here", pyfmt::str_repr(&name));
                Err(self.error(None, &problem, start))
            }
            (Tag::Scalar(tag), NodeKind::Scalar(text)) => self.construct_scalar(text, tag, start),
            (Tag::Scalar(ScalarTag::Merge | ScalarTag::Value | ScalarTag::Yaml), _) => {
                let Tag::Scalar(tag) = self.nodes[node].tag else {
                    unreachable!()
                };
                Err(self.undefined_tag(&format!("{CORE_PREFIX}{}", &tag.short_name()[2..]), start))
            }
            (Tag::Scalar(_), kind) => Err(self.error(None, &expected("scalar", kind), start)),
            (Tag::Seq, NodeKind::Sequence(items)) => {
                let items = items.clone();
                self.open[node] = true;
                let list = items
                    .into_iter()
                    .map(|item| self.construct(item))
                    .collect::<Result<Vec<_>, _>>();
                self.open[node] = false;
                list.map(Value::List)
            }
            (Tag::Seq, kind) => Err(self.error(None, &expected("sequence", kind), start)),
            (Tag::Map, NodeKind::Mapping(_)) => {
                self.flatten_mapping(node)?;
                self.open[node] = true;
                let map = self.construct_mapping(node, start);
                self.open[node] = false;
                map
            }
            (Tag::Map, kind) => Err(self.error(None, &expected("mapping", kind), start)),
        }
    }

    fn construct_mapping(&mut self, node: usize, start: Pos) -> Result<Value, YamlError> {
        let mut map = Map::new();
        let pairs = self.mapping_pairs(node).to_vec();
        for (key_node, value_node) in pairs {
            let key = self.construct(key_node)?;
            if key.is_list() || key.is_map() {
                let context = Some(("while constructing a mapping", start));
                return Err(self.error(context, "found unhashable key", self.nodes[key_node].start));
            }
            let value = self.construct(value_node)?;
            // A repeated key keeps its first position and takes the last value, as a dict does.
            map.insert(key, value);
        }
        Ok(Value::Map(map))
    }

    fn undefined_tag(&self, name: &str, mark: Pos) -> YamlError {
        let problem = format!(
            "could not determine a constructor for the tag {}",
            pyfmt::str_repr(name)
        );
        self.error(None, &problem, mark)
    }

    fn construct_scalar(&self, text: &str, tag: ScalarTag, mark: Pos) -> Result<Value, YamlError> {
        match tag {
            ScalarTag::Null => Ok(Value::Null),
            ScalarTag::Bool => match text.to_lowercase().as_str() {
                "yes" | "true" | "on" => Ok(Value::Bool(true)),
                "no" | "false" | "off" => Ok(Value::Bool(false)),
                _ => Err(self.error(None, &format!("found no bool: {}", pyfmt::str_repr(text)), mark)),
            },
            ScalarTag::Int => construct_int(text).map_err(|problem| self.error(None, &problem, mark)),
            ScalarTag::Float => construct_float(text).map_err(|problem| self.error(None, &problem, mark)),
            ScalarTag::Str => Ok(Value::Str(text.to_string())),
            // A timestamp stays the text it was written as: a value has no date. One Python has no date for
            // (`2023-02-29`) is an error there and here.
            ScalarTag::Timestamp if is_calendar_time(text) => Ok(Value::Str(text.to_string())),
            ScalarTag::Timestamp => {
                Err(self.error(None, &format!("found no date or time: {}", pyfmt::str_repr(text)), mark))
            }
            // PyYAML has a value for a merge key only inside a mapping, and none for the other two.
            ScalarTag::Merge | ScalarTag::Value | ScalarTag::Yaml => {
                Err(self.undefined_tag(&format!("{CORE_PREFIX}{}", &tag.short_name()[2..]), mark))
            }
        }
    }
}

/// `int(text, base)` of Python for a text without underscores; None for a text that is no integer, and the
/// largest value for one beyond 128 bits, which no caller accepts either.
fn python_int(text: &str, base: u32) -> Option<i128> {
    let trimmed = pyfmt::strip(text);
    let (negative, unsigned) = match trimmed.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, trimmed.strip_prefix('+').unwrap_or(trimmed)),
    };
    // Python lets the prefix of the base stand before the digits.
    let prefixes: &[&str] = match base {
        2 => &["0b", "0B"],
        8 => &["0o", "0O"],
        16 => &["0x", "0X"],
        _ => &[],
    };
    let digits = prefixes
        .iter()
        .find_map(|prefix| unsigned.strip_prefix(prefix))
        .unwrap_or(unsigned);
    if digits.is_empty() {
        return None;
    }
    let mut magnitude: i128 = 0;
    for ch in digits.chars() {
        let digit = pyfmt::decimal_digit(ch)
            .or_else(|| ch.to_digit(36))
            .filter(|digit| *digit < base)?;
        magnitude = magnitude
            .checked_mul(i128::from(base))
            .and_then(|m| m.checked_add(i128::from(digit)))
            .unwrap_or(i128::MAX);
    }
    Some(if negative { -magnitude } else { magnitude })
}

/// `construct_yaml_int`: binary, octal (a leading 0), hexadecimal, base 60 (`1:30`) and decimal, with underscores.
fn construct_int(text: &str) -> Result<Value, String> {
    let invalid = || format!("found no integer: {}", pyfmt::str_repr(text));
    let cleaned = text.replace('_', "");
    let (negative, body) = match cleaned.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, cleaned.strip_prefix('+').unwrap_or(&cleaned)),
    };
    let magnitude = if body == "0" {
        Some(0)
    } else if let Some(digits) = body.strip_prefix("0b") {
        python_int(digits, 2)
    } else if let Some(digits) = body.strip_prefix("0x") {
        python_int(digits, 16)
    } else if body.starts_with('0') {
        python_int(body, 8)
    } else if body.contains(':') {
        let mut total: Option<i128> = Some(0);
        for digit in body.split(':') {
            let digit = python_int(digit, 10);
            total = total
                .zip(digit)
                .map(|(total, digit)| total.saturating_mul(60).saturating_add(digit));
        }
        total
    } else {
        python_int(body, 10)
    };
    let magnitude = magnitude.ok_or_else(invalid)?;
    let signed = if negative {
        magnitude.saturating_neg()
    } else {
        magnitude
    };
    i64::try_from(signed)
        .map(Value::Int)
        .map_err(|_| format!("found the integer {text}, which does not fit in 64 bits"))
}

/// `construct_yaml_float`: `.inf`, `.nan`, base 60 (`1:30.5`) and decimal, with underscores.
fn construct_float(text: &str) -> Result<Value, String> {
    let invalid = || format!("found no float: {}", pyfmt::str_repr(text));
    let cleaned = text.replace('_', "").to_lowercase();
    let (sign, body) = match cleaned.strip_prefix('-') {
        Some(rest) => (-1.0, rest),
        None => (1.0, cleaned.strip_prefix('+').unwrap_or(&cleaned)),
    };
    let magnitude = if body == ".inf" {
        f64::INFINITY
    } else if body == ".nan" {
        f64::NAN
    } else if body.contains(':') {
        // Summed from the least significant digit, as PyYAML does: the rounding is the same.
        let digits = body
            .split(':')
            .map(|d| pyfmt::parse_float(d).ok_or_else(invalid))
            .collect::<Result<Vec<_>, _>>()?;
        let mut base = 1.0;
        let mut total = 0.0;
        for digit in digits.into_iter().rev() {
            total += digit * base;
            base *= 60.0;
        }
        total
    } else {
        pyfmt::parse_float(body).ok_or_else(invalid)?
    };
    Ok(Value::Float(sign * magnitude))
}

fn mark_of(pos: Pos) -> Mark {
    Mark {
        line: pos.line as u32 + 1,
        column: pos.column as u32 + 1,
    }
}

/// Marks of the nodes by JSON pointer, read from the tree as written.
fn build_source_map(buffer: &[char], nodes: &[Node], root: usize) -> Result<SourceMap, YamlError> {
    struct Walk<'a> {
        buffer: &'a [char],
        nodes: &'a [Node],
        open: Vec<bool>,
        map: SourceMap,
    }
    impl Walk<'_> {
        fn walk(&mut self, node: usize, path: &str) -> Result<(), YamlError> {
            let current = &self.nodes[node];
            self.map.insert(path.to_string(), mark_of(current.start));
            if self.open[node] {
                return Err(YamlError::marked(self.buffer, None, None, HOLDS_ITSELF, current.start));
            }
            self.open[node] = true;
            match &current.kind {
                NodeKind::Scalar(_) => {}
                NodeKind::Sequence(items) => {
                    for (index, item) in items.iter().enumerate() {
                        self.walk(*item, &format!("{path}/{index}"))?;
                    }
                }
                NodeKind::Mapping(pairs) => {
                    for (key, value) in pairs {
                        // A key that is no scalar has no text to name its value by.
                        if let NodeKind::Scalar(key_text) = &self.nodes[*key].kind {
                            self.walk(*value, &format!("{path}/{}", json_pointer_escape(key_text)))?;
                        }
                    }
                }
            }
            self.open[node] = false;
            Ok(())
        }
    }
    let mut walk = Walk {
        buffer,
        nodes,
        open: vec![false; nodes.len()],
        map: SourceMap::new(),
    };
    walk.walk(root, "")?;
    Ok(walk.map)
}

fn load_document(text: &str, flavor: Flavor, with_source: bool) -> Result<(Value, SourceMap), YamlError> {
    // A design file was read by libyaml (PyYAML's C loader) and, where that failed, by PyYAML's own loader, which
    // gave the message. The two read the same document the same way but for the cases the scanner lists.
    if flavor == Flavor::Design {
        if let Ok(loaded) = load_as(text, flavor, with_source, true) {
            return Ok(loaded);
        }
    }
    load_as(text, flavor, with_source, false)
}

fn load_as(text: &str, flavor: Flavor, with_source: bool, libyaml: bool) -> Result<(Value, SourceMap), YamlError> {
    let parser = Parser::new(text, libyaml)?;
    let mut composer = Composer::new(parser, flavor);
    let Some(root) = composer.get_single_node()? else {
        return Ok((Value::Null, SourceMap::new()));
    };
    let Composer { parser, nodes, .. } = composer;
    let buffer = parser.buffer();
    // The source map reads the tree as written; making the value flattens merge keys in place.
    let source_map = if with_source {
        build_source_map(buffer, &nodes, root)?
    } else {
        SourceMap::new()
    };
    let open = vec![false; nodes.len()];
    let mut constructor = Constructor { buffer, nodes, open };
    Ok((constructor.construct(root)?, source_map))
}

/// Value of the one document of `text`; `Value::Null` for a text without a document.
pub fn load(text: &str, flavor: Flavor) -> Result<Value, YamlError> {
    load_document(text, flavor, false).map(|(value, _)| value)
}

/// Value of the one document of `text` and the line and column of each of its nodes by JSON pointer.
///
/// The marks are those of the document as written: a value reached through an alias has the place of its
/// anchor, and the keys a merge key brings in are not listed under the mapping that merges them.
pub fn load_with_source(text: &str, flavor: Flavor) -> Result<(Value, SourceMap), YamlError> {
    load_document(text, flavor, true)
}

/// The pattern `SafeConstructor` takes a timestamp apart with.
fn timestamp_parts() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(concat!(
            r"^(?P<year>[0-9]{4})-(?P<month>[0-9][0-9]?)-(?P<day>[0-9][0-9]?)",
            r"(?:(?:[Tt]|[ \t]+)(?P<hour>[0-9][0-9]?):(?P<minute>[0-9][0-9]):(?P<second>[0-9][0-9])(?:\.[0-9]*)?",
            r"(?:[ \t]*(?:Z|[-+](?P<tz_hour>[0-9][0-9]?)(?::(?P<tz_minute>[0-9][0-9]))?))?)?$",
        ))
        .expect("pattern")
    })
}

/// Whether Python has a date or a date with a time for the text of a timestamp: `datetime` refuses a day that is
/// in no calendar, an hour past 23 and a time zone a day or more away.
fn is_calendar_time(text: &str) -> bool {
    let Some(parts) = timestamp_parts().captures(text.strip_suffix('\n').unwrap_or(text)) else {
        return false;
    };
    let number = |name: &str| parts.name(name).and_then(|part| part.as_str().parse::<u32>().ok());
    let (Some(year), Some(month), Some(day)) = (number("year"), number("month"), number("day")) else {
        return false;
    };
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    if year == 0 || day == 0 || day > days {
        return false;
    }
    let time_fits = number("hour").map_or(true, |hour| hour < 24)
        && number("minute").map_or(true, |minute| minute < 60)
        && number("second").map_or(true, |second| second < 60);
    let zone_minutes = number("tz_hour").unwrap_or(0) * 60 + number("tz_minute").unwrap_or(0);
    time_fits && zone_minutes < 24 * 60
}

/// Whether `yaml.safe_load(text)` is a date or a date with a time, which `load` gives as the text it is written as.
///
/// True for a document of one scalar that PyYAML reads as a timestamp; `load` fails on one Python has no date
/// for. A caller that treated such a value apart from text asks this, since a `Value` cannot tell.
pub fn loads_timestamp(text: &str) -> bool {
    let Ok(parser) = Parser::new(text, false) else {
        return false;
    };
    let mut composer = Composer::new(parser, Flavor::Safe);
    let Ok(Some(root)) = composer.get_single_node() else {
        return false;
    };
    match &composer.nodes[root] {
        Node {
            tag: Tag::Scalar(ScalarTag::Timestamp),
            kind: NodeKind::Scalar(value),
            ..
        } => is_calendar_time(value),
        _ => false,
    }
}

/// What the root node of a document is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RootKind {
    Scalar,
    Sequence,
    Mapping,
}

/// Kind of the root node `yaml.compose(text, Loader=yaml.SafeLoader)` gives; None for a text without a document.
///
/// The document is checked for its syntax, anchors and aliases only: no value is made, so a tag without a
/// constructor, a key that is a list or a date of no calendar is no error here, as it is none for `yaml.compose`.
pub fn root_kind(text: &str) -> Result<Option<RootKind>, YamlError> {
    let parser = Parser::new(text, false)?;
    let mut composer = Composer::new(parser, Flavor::Safe);
    Ok(composer.get_single_node()?.map(|root| match composer.nodes[root].kind {
        NodeKind::Scalar(_) => RootKind::Scalar,
        NodeKind::Sequence(_) => RootKind::Sequence,
        NodeKind::Mapping(_) => RootKind::Mapping,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Texts with `repr()` of what PyYAML 6.0.1 loads from them: `yaml.safe_load`, then the loader of design files.
    #[test]
    fn values_are_those_of_pyyaml() {
        let cases = [
            (
                "a: 1\nb: [yes, No, on, OFF, ~, null, 010, 0x1F, 0b101, 1_000, 1:30, -1:30.5, 1.5, .5, 1., 1e3, \
                 1.5e3, 1e-3, .inf, -.INF, .NaN, +12, '12']\n",
                "{'a': 1, 'b': [True, False, True, False, None, None, 8, 31, 5, 1000, 90, -90.5, 1.5, 0.5, 1.0, \
                 '1e3', '1.5e3', '1e-3', inf, -inf, nan, 12, '12']}",
                "{'a': 1, 'b': [True, False, True, False, None, None, 8, 31, 5, 1000, 90, -90.5, 1.5, 0.5, 1.0, \
                 1000.0, 1500.0, 0.001, inf, -inf, nan, 12, '12']}",
            ),
            (
                "base: &base {a: 1, b: 2}\nfirst:\n  <<: *base\n  b: 3\nsecond:\n  <<: [{a: 10, c: 30}, *base]\n  \
                 d: 4\n",
                "{'base': {'a': 1, 'b': 2}, 'first': {'a': 1, 'b': 3}, 'second': {'a': 10, 'b': 2, 'c': 30, 'd': 4}}",
                "{'base': {'a': 1, 'b': 2}, 'first': {'a': 1, 'b': 3}, 'second': {'a': 10, 'b': 2, 'c': 30, 'd': 4}}",
            ),
            ("a: 1\nb: 2\na: 3\n", "{'a': 3, 'b': 2}", "{'a': 3, 'b': 2}"),
            (
                "text: |\n  line one\n  line two\nfolded: >-\n  one\n  two\n\n  three\nkept: |+\n  x\n\nquoted: \
                 \"tab\\there \\u00e9 \\\n  joined\"\nsingle: 'it''s'\nplain: several words\n  on two lines\n",
                "{'text': 'line one\\nline two\\n', 'folded': 'one two\\nthree', 'kept': 'x\\n\\n', 'quoted': \
                 'tab\\there é joined', 'single': \"it's\", 'plain': 'several words on two lines'}",
                "{'text': 'line one\\nline two\\n', 'folded': 'one two\\nthree', 'kept': 'x\\n\\n', 'quoted': \
                 'tab\\there é joined', 'single': \"it's\", 'plain': 'several words on two lines'}",
            ),
            (
                "- !!str 12\n- !!int '12'\n- !!float 1\n- !!null ''\n- !!bool 'yes'\n- ! 12\n- !!int \"0o17\"\n",
                "['12', 12, 1.0, None, True, 12, 15]",
                "['12', 12, 1.0, None, True, 12, 15]",
            ),
            (
                "? complex key\n: value\nempty:\n- \n-\n",
                "{'complex key': 'value', 'empty': [None, None]}",
                "{'complex key': 'value', 'empty': [None, None]}",
            ),
            (
                "[a, b: c, {d: e, f}, [g]]",
                "['a', {'b': 'c'}, {'d': 'e', 'f': None}, ['g']]",
                "['a', {'b': 'c'}, {'d': 'e', 'f': None}, ['g']]",
            ),
            ("", "None", "None"),
            ("# only a comment\n", "None", "None"),
            ("--- \n...\n", "None", "None"),
            ("1.5e3", "'1.5e3'", "1500.0"),
            (
                "%YAML 1.1\n%TAG !e! tag:yaml.org,2002:\n---\n- !e!str 1\n",
                "['1']",
                "['1']",
            ),
            ("a: &a {<<: *a}\n", "{'a': {}}", "{'a': {}}"),
        ];
        for (text, safe, design) in cases {
            assert_eq!(load(text, Flavor::Safe).unwrap().py_repr(), safe, "{text:?}");
            assert_eq!(load(text, Flavor::Design).unwrap().py_repr(), design, "{text:?}");
        }
    }

    /// A timestamp is a date in PyYAML; here it stays the text, for want of a type.
    #[test]
    fn timestamp_stays_text() {
        let value = load("at: 2024-01-31\nlater: 2024-01-31 10:00:00\n", Flavor::Safe).unwrap();
        assert_eq!(value.py_repr(), "{'at': '2024-01-31', 'later': '2024-01-31 10:00:00'}");
        // `datetime` raises on a day that is in no calendar, so the document does not load.
        let error = load("at: 2023-02-29\n", Flavor::Safe).unwrap_err();
        assert!(
            error.message.starts_with("found no date or time: '2023-02-29'\n"),
            "{}",
            error.message
        );
        assert!(load("!!timestamp soon", Flavor::Design).is_err());
    }

    /// Texts PyYAML refuses, with `str()` of its error.
    #[test]
    fn errors_have_the_text_of_pyyaml() {
        let cases = [
            (
                "a: [1, 2\nb: 3\n",
                "while parsing a flow sequence\n  in \"<unicode string>\", line 1, column 4:\n    a: [1, 2\n       \
                 ^\nexpected ',' or ']', but got ':'\n  in \"<unicode string>\", line 2, column 2:\n    b: 3\n     ^",
            ),
            (
                "a: 1\n b: 2\n",
                "mapping values are not allowed here\n  in \"<unicode string>\", line 2, column 3:\n     b: \
                 2\n      ^",
            ),
            (
                "a: *missing\n",
                "found undefined alias 'missing'\n  in \"<unicode string>\", line 1, column 4:\n    a: \
                 *missing\n       ^",
            ),
            (
                "a: &x 1\nb: &x 2\n",
                "found duplicate anchor 'x'; first occurrence\n  in \"<unicode string>\", line 1, column 4:\n    a: \
                 &x 1\n       ^\nsecond occurrence\n  in \"<unicode string>\", line 2, column 4:\n    b: &x \
                 2\n       ^",
            ),
            (
                "a: 1\n---\nb: 2\n",
                "expected a single document in the stream\n  in \"<unicode string>\", line 1, column 1:\n    a: \
                 1\n    ^\nbut found another document\n  in \"<unicode string>\", line 2, column 1:\n    ---\n    ^",
            ),
            (
                "- \tb\n",
                "while scanning for the next token\nfound character '\\t' that cannot start any token\n  in \
                 \"<unicode string>\", line 1, column 3:\n    - \tb\n      ^",
            ),
            (
                "a: \"\\q\"\n",
                "while scanning a double-quoted scalar\n  in \"<unicode string>\", line 1, column 4:\n    a: \
                 \"\\q\"\n       ^\nfound unknown escape character 'q'\n  in \"<unicode string>\", line 1, column \
                 6:\n    a: \"\\q\"\n         ^",
            ),
            (
                "a\u{1}b",
                "unacceptable character #x0001: special characters are not allowed\n  in \"<unicode string>\", \
                 position 1",
            ),
            (
                "a: !custom 1\n",
                "could not determine a constructor for the tag '!custom'\n  in \"<unicode string>\", line 1, column \
                 4:\n    a: !custom 1\n       ^",
            ),
            (
                "{[1]: 2}\n",
                "while constructing a mapping\n  in \"<unicode string>\", line 1, column 1:\n    {[1]: 2}\n    ^\n\
                 found unhashable key\n  in \"<unicode string>\", line 1, column 2:\n    {[1]: 2}\n     ^",
            ),
            (
                "x: 'abc\n",
                "while scanning a quoted scalar\n  in \"<unicode string>\", line 1, column 4:\n    x: 'abc\n       \
                 ^\nfound unexpected end of stream\n  in \"<unicode string>\", line 2, column 1:\n    \n    ^",
            ),
            (
                "a:\n  - b\n c\n",
                "while parsing a block mapping\n  in \"<unicode string>\", line 1, column 1:\n    a:\n    ^\n\
                 expected <block end>, but found '<scalar>'\n  in \"<unicode string>\", line 3, column 2:\n     \
                 c\n     ^",
            ),
            (
                "<<: 1\n",
                "while constructing a mapping\n  in \"<unicode string>\", line 1, column 1:\n    <<: 1\n    ^\n\
                 expected a mapping or list of mappings for merging, but found scalar\n  in \"<unicode string>\", \
                 line 1, column 5:\n    <<: 1\n        ^",
            ),
            (
                "- <<\n",
                "could not determine a constructor for the tag 'tag:yaml.org,2002:merge'\n  in \"<unicode \
                 string>\", line 1, column 3:\n    - <<\n      ^",
            ),
            (
                "a:\n\tb: 1\n",
                "while scanning for the next token\nfound character '\\t' that cannot start any token\n  in \
                 \"<unicode string>\", line 2, column 1:\n    \tb: 1\n    ^",
            ),
            (
                "k: [x, x, x, x, x, x, x, x, x, x, x, x, x, x, x, x, x, x, x, x, x, x, x, x, x, x, x, x, x, x, x, \
                 x, x, x, x, x, x, x, x, x, } y y y y y y y y y y y y y y y y y y y y y y y y y y y y y y y y y y y \
                 y y y y y \n",
                "while parsing a flow node\nexpected the node content, but found '}'\n  in \"<unicode string>\", \
                 line 1, column 125:\n     ... , x, x, x, x, x, x, x, x, x, x, } y y y y y y y y y y y y y y y  \
                 ... \n                                         ^",
            ),
        ];
        for (text, message) in cases {
            assert_eq!(load(text, Flavor::Safe).unwrap_err().message, message, "{text:?}");
            assert_eq!(load(text, Flavor::Design).unwrap_err().message, message, "{text:?}");
        }
    }

    /// Python has integers of any size; a value has 64 bits, and the error names the number.
    #[test]
    fn integer_beyond_64_bits_is_an_error() {
        assert_eq!(load("9223372036854775807", Flavor::Safe).unwrap(), Value::Int(i64::MAX));
        assert_eq!(
            load("-9223372036854775808", Flavor::Safe).unwrap(),
            Value::Int(i64::MIN)
        );
        let error = load("limit: 9223372036854775808\n", Flavor::Safe).unwrap_err();
        assert_eq!(
            error.message,
            "found the integer 9223372036854775808, which does not fit in 64 bits\n  in \"<unicode string>\", line 1, \
             column 8:\n    limit: 9223372036854775808\n           ^"
        );
    }

    #[test]
    fn nesting_has_a_limit() {
        let nested = |depth: usize| format!("{}{}", "[".repeat(depth), "]".repeat(depth));
        let (value, map) = load_with_source(&nested(MAX_DEPTH), Flavor::Design).unwrap();
        assert_eq!(map.len(), MAX_DEPTH);
        assert_eq!(crate::yaml::dump(&value, &Default::default()).len(), 2 * MAX_DEPTH + 1);
        let error = load(&nested(MAX_DEPTH + 1), Flavor::Safe).unwrap_err();
        assert!(
            error
                .message
                .starts_with("found collections nested more than 200 deep\n"),
            "{}",
            error.message
        );
        assert!(load(&"[".repeat(1_000_000), Flavor::Design).is_err());
    }

    #[test]
    fn structure_that_holds_itself_is_an_error() {
        assert!(load("&a [*a]", Flavor::Safe).is_err());
        assert!(load("&a {b: *a}", Flavor::Design).is_err());
        assert!(load_with_source("&a {b: *a}", Flavor::Design).is_err());
    }

    /// What libyaml, which read the design files, accepts and PyYAML's own loader does not, or reads otherwise.
    #[test]
    fn design_flavor_reads_as_libyaml() {
        let cases = [
            (
                "a: 1\t# comment\nb:\tword\tword\t\nc: [x,\ty]\n",
                "{'a': 1, 'b': 'word\\tword', 'c': ['x', 'y']}",
                None,
            ),
            ("{url: http://host/path?x=1}\n", "{'url': 'http://host/path?x=1'}", None),
            ("a: !\n", "{'a': ''}", Some("{'a': None}")),
            ("a: |\t\n  text\n", "{'a': 'text\\n'}", None),
            ("- >#comment\n  text\n", "['text\\n']", None),
        ];
        for (text, design, safe) in cases {
            assert_eq!(load(text, Flavor::Design).unwrap().py_repr(), design, "{text:?}");
            assert_eq!(
                load(text, Flavor::Safe).ok().map(|value| value.py_repr()).as_deref(),
                safe,
                "{text:?}"
            );
        }
    }

    fn marks(text: &str) -> Vec<(String, u32, u32)> {
        let (_, map) = load_with_source(text, Flavor::Design).unwrap();
        let mut marks: Vec<_> = map
            .into_iter()
            .map(|(pointer, mark)| (pointer, mark.line, mark.column))
            .collect();
        marks.sort();
        marks
    }

    /// Source maps of `YamlParser._parse`: a node is where it is written, an alias where its anchor is.
    #[test]
    fn source_map_is_that_of_the_python_parser() {
        let expected = [
            ("", 1, 1),
            ("/alias", 6, 9),
            ("/alias/deep", 7, 9),
            ("/anchor", 6, 9),
            ("/anchor/deep", 7, 9),
            ("/empty", 5, 7),
            ("/list", 3, 3),
            ("/list/0", 3, 5),
            ("/list/1", 4, 5),
            ("/list/1/a~1b", 4, 19),
            ("/list/1/k", 4, 9),
            ("/merged", 10, 3),
            ("/merged/<<", 6, 9),
            ("/merged/<</deep", 7, 9),
            ("/merged/own", 11, 8),
            ("/name", 1, 7),
            ("/~0", 12, 4),
        ];
        let text = "name: x\nlist:\n  - a\n  - {k: v, 'a/b': 1}\nempty:\nanchor: &id\n  deep: 1\nalias: *id\n\
                    merged:\n  <<: *id\n  own: 2\n~: tilde\n";
        assert_eq!(
            marks(text),
            expected.map(|(pointer, line, column)| (pointer.to_string(), line, column)),
            "{text:?}"
        );
        let expected = [("", 1, 1), ("/a", 1, 5), ("/b", 1, 10)];
        let text = "{a: , b: }\n";
        assert_eq!(
            marks(text),
            expected.map(|(pointer, line, column)| (pointer.to_string(), line, column)),
            "{text:?}"
        );
        let expected = [("", 1, 1), ("/0", 1, 3), ("/1", 2, 3), ("/2", 3, 2)];
        let text = "- !!str tagged\n- &anchored value\n- \n";
        assert_eq!(
            marks(text),
            expected.map(|(pointer, line, column)| (pointer.to_string(), line, column)),
            "{text:?}"
        );
    }

    /// Texts with whether `yaml.safe_load` gives a `datetime.date` or `datetime.datetime` for them.
    #[test]
    fn timestamps_are_told_from_text() {
        let cases = [
            ("2026-01-02", true),
            ("2026-1-2", false),
            (" 2026-01-02 # date\n", true),
            ("'2026-01-02'", false),
            ("\"2026-01-02\"", false),
            ("2026-01-02 10:20:30", true),
            ("2026-01-02T10:20:30.5Z", true),
            ("2026-01-02t10:20:30 +09:00", true),
            ("2026-01-02 10:20:30 -5", true),
            ("2001-12-14 21:59:43.10 -5", true),
            ("2026-02-29", false),
            ("2024-02-29", true),
            ("2026-13-01", false),
            ("2026-00-10", false),
            ("2026-04-31", false),
            ("0000-01-01", false),
            ("2026-01-02 24:00:00", false),
            ("2026-01-02 10:60:00", false),
            ("2026-01-02 10:20:60", false),
            ("2026-01-02 10:20:30 +24:00", false),
            ("2026-01-02 10:20:30 +23:59", true),
            ("2026-01-02 10:20:30 +99", false),
            ("2026-01-02 10:20", false),
            ("date: 2026-01-02", false),
            ("[2026-01-02]", false),
            ("!!timestamp 2026-01-02", true),
            ("!!timestamp '2026-01-02'", true),
            ("!!timestamp nope", false),
            ("!!str 2026-01-02", false),
            ("2026-01-02x", false),
            ("20260102", false),
            ("", false),
            ("a: [", false),
            ("9999-12-31", true),
            ("2026-01-02\t10:20:30", false),
            ("- 2026-01-02\n", false),
        ];
        for (text, told) in cases {
            assert_eq!(loads_timestamp(text), told, "{text:?}");
        }
    }

    /// Texts with the kind of node `yaml.compose` gives for them, or its failure.
    #[test]
    fn root_kind_is_that_of_compose() {
        let cases = [
            ("{d: 2024-13-01, u: _}", Ok(Some(RootKind::Mapping))),
            ("[a, _]", Ok(Some(RootKind::Sequence))),
            ("plain _ text", Ok(Some(RootKind::Scalar))),
            ("a: _", Ok(Some(RootKind::Mapping))),
            ("- !custom x\n", Ok(Some(RootKind::Sequence))),
            ("{[a]: 1}", Ok(Some(RootKind::Mapping))),
            ("!!set {a}", Ok(Some(RootKind::Mapping))),
            ("", Ok(None)),
            ("# none\n", Ok(None)),
            ("&a [*a]", Ok(Some(RootKind::Sequence))),
            ("'quoted'", Ok(Some(RootKind::Scalar))),
            ("{a: 1", Err(())),
            ("a: *unknown", Err(())),
            ("a\n---\nb\n", Err(())),
            ("99999999999999999999", Ok(Some(RootKind::Scalar))),
        ];
        for (text, kind) in cases {
            assert_eq!(root_kind(text).map_err(|_| ()), kind, "{text:?}");
        }
    }

    #[test]
    fn document_without_a_node_has_no_source_map() {
        let (value, map) = load_with_source("# nothing\n", Flavor::Design).unwrap();
        assert_eq!(value, Value::Null);
        assert!(map.is_empty());
    }
}
