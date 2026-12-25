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

//! Writing a `Value` as `yaml.safe_dump` writes it.
//!
//! The text is made in the three steps of PyYAML: the representer gives each value its text and orders the keys,
//! the serializer decides whether the text reads back as the same type without a tag, and the emitter chooses
//! the style of each scalar and breaks the lines. The emitter is a port of `emitter.py` and keeps its names;
//! its queue of events is replaced by a walk over the nodes, which sees the same things ahead.

use std::cmp::Ordering;

use super::resolver::{resolve_plain, ScalarTag};
use crate::pyfmt;
use crate::value::Value;

/// Options of `yaml.safe_dump` the builder sets; the defaults are PyYAML's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DumpOptions {
    /// Write the keys of a mapping in sorted order when they can be compared, else in the order they have.
    pub sort_keys: bool,
    /// Write every collection in flow style (`[a, b]`, `{a: b}`) instead of block style.
    pub default_flow_style: bool,
    /// Column after which a line is broken at the next space; 4 or less means 80.
    pub width: usize,
}

impl Default for DumpOptions {
    fn default() -> Self {
        DumpOptions {
            sort_keys: true,
            default_flow_style: false,
            width: 80,
        }
    }
}

/// What a dumper derived from `yaml.SafeDumper` changes; the default changes nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DumperStyle {
    /// Write every list in flow style whatever `default_flow_style` says, as a representer of `list` that
    /// passes `flow_style=True` does.
    pub flow_sequences: bool,
    /// Ask for the literal style (`|`) for a string that holds a line feed, as a representer of `str` that
    /// passes `style="|"` does; a string the style cannot hold is written in double quotes.
    pub literal_multiline_strings: bool,
    /// Write a second line break after each line break made while one indentation level is open, as an
    /// override of `write_line_break` that looks at `len(self.indents)` does: a blank line follows each entry
    /// of the top collection.
    pub blank_line_at_top_level: bool,
}

/// `yaml.safe_dump(value, sort_keys=..., default_flow_style=..., width=...)`.
///
/// A list or a mapping Python held in two places was written once and referred to (`&id001`, `*id001`); a
/// `Value` holds copies, so each is written in full.
pub fn dump(value: &Value, options: &DumpOptions) -> String {
    dump_styled(value, options, &DumperStyle::default())
}

/// `yaml.dump(value, Dumper=..., sort_keys=..., default_flow_style=..., width=...)` for a dumper derived from
/// `yaml.SafeDumper` that differs from it as `style` says.
pub fn dump_styled(value: &Value, options: &DumpOptions, style: &DumperStyle) -> String {
    let node = represent(value, options.sort_keys);
    let mut emitter = Emitter {
        out: String::new(),
        style: *style,
        flow_style: options.default_flow_style,
        best_width: if options.width > 2 * BEST_INDENT {
            options.width
        } else {
            80
        },
        indents: Vec::new(),
        indent: None,
        flow_level: 0,
        column: 0,
        whitespace: true,
        indention: true,
        open_ended: false,
    };
    emitter.expect_node(
        &node,
        Context {
            root: true,
            ..Context::default()
        },
    );
    // The end of the document, then of the stream: `...` closes a document that ends in a plain scalar.
    emitter.write_indent();
    if emitter.open_ended {
        emitter.write_indicator("...", true, false, false);
        emitter.write_indent();
    }
    emitter.out
}

const BEST_INDENT: usize = 2;

/// Node of the representation: a scalar has the text it is written as.
enum Node {
    Scalar { tag: ScalarTag, text: Vec<char> },
    Sequence(Vec<Node>),
    Mapping(Vec<(Node, Node)>),
}

fn scalar(tag: ScalarTag, text: &str) -> Node {
    Node::Scalar {
        tag,
        text: text.chars().collect(),
    }
}

/// `SafeRepresenter.represent_float`.
fn float_text(x: f64) -> String {
    if x.is_nan() {
        ".nan".to_string()
    } else if x.is_infinite() {
        if x > 0.0 { ".inf" } else { "-.inf" }.to_string()
    } else {
        let text = pyfmt::float_repr(x).to_lowercase();
        // `1e+16` is no float for the YAML 1.1 resolver, `1.0e+16` is.
        if !text.contains('.') && text.contains('e') {
            text.replacen('e', ".0e", 1)
        } else {
            text
        }
    }
}

/// Order of two integers or floats as Python orders them: by value, without rounding the integer.
fn compare_numbers(a: &Value, b: &Value) -> Ordering {
    fn int_float(i: i64, f: f64) -> Ordering {
        if f.is_nan() {
            return Ordering::Equal;
        }
        // 2^63 and beyond is above every integer here; below it the whole part of the float fits.
        if f >= 9_223_372_036_854_775_808.0 {
            return Ordering::Less;
        }
        if f < -9_223_372_036_854_775_808.0 {
            return Ordering::Greater;
        }
        let whole = f.trunc();
        i.cmp(&(whole as i64))
            .then_with(|| 0.0_f64.partial_cmp(&(f - whole)).unwrap_or(Ordering::Equal))
    }
    let as_number = |value: &Value| match value {
        Value::Bool(flag) => Value::Int(i64::from(*flag)),
        other => other.clone(),
    };
    match (as_number(a), as_number(b)) {
        (Value::Int(x), Value::Int(y)) => x.cmp(&y),
        (Value::Float(x), Value::Float(y)) => x.partial_cmp(&y).unwrap_or(Ordering::Equal),
        (Value::Int(x), Value::Float(y)) => int_float(x, y),
        (Value::Float(x), Value::Int(y)) => int_float(y, x).reverse(),
        _ => Ordering::Equal,
    }
}

/// `sorted(mapping.items())` where Python can compare the keys; None where it raises `TypeError` and PyYAML
/// keeps the order of the mapping: keys of mixed types, or a null among several keys.
fn sorted_pairs<'a>(pairs: &[(&'a Value, &'a Value)]) -> Option<Vec<(&'a Value, &'a Value)>> {
    let mut sorted = pairs.to_vec();
    if pairs.len() < 2 {
        return Some(sorted);
    }
    let is_number = |value: &Value| matches!(value, Value::Bool(_) | Value::Int(_) | Value::Float(_));
    if pairs.iter().all(|(key, _)| key.is_str()) {
        // Python orders strings by code point, which is the order of their UTF-8 bytes.
        sorted.sort_by(|a, b| a.0.as_str().cmp(&b.0.as_str()));
        Some(sorted)
    } else if pairs.iter().all(|(key, _)| is_number(key)) {
        sorted.sort_by(|a, b| compare_numbers(a.0, b.0));
        Some(sorted)
    } else {
        None
    }
}

/// `SafeRepresenter.represent_data`.
fn represent(value: &Value, sort_keys: bool) -> Node {
    match value {
        Value::Null => scalar(ScalarTag::Null, "null"),
        Value::Bool(flag) => scalar(ScalarTag::Bool, if *flag { "true" } else { "false" }),
        Value::Int(number) => scalar(ScalarTag::Int, &number.to_string()),
        Value::Float(number) => scalar(ScalarTag::Float, &float_text(*number)),
        Value::Str(text) => scalar(ScalarTag::Str, text),
        Value::List(items) => Node::Sequence(items.iter().map(|item| represent(item, sort_keys)).collect()),
        Value::Map(map) => {
            let mut pairs: Vec<(&Value, &Value)> = map.iter().collect();
            if sort_keys {
                if let Some(sorted) = sorted_pairs(&pairs) {
                    pairs = sorted;
                }
            }
            Node::Mapping(
                pairs
                    .into_iter()
                    .map(|(k, v)| (represent(k, sort_keys), represent(v, sort_keys)))
                    .collect(),
            )
        }
    }
}

/// What the characters of a scalar allow: `Emitter.analyze_scalar` with `allow_unicode` off.
struct Analysis {
    empty: bool,
    multiline: bool,
    allow_flow_plain: bool,
    allow_block_plain: bool,
    allow_single_quoted: bool,
    allow_block: bool,
}

fn is_break(ch: char) -> bool {
    matches!(ch, '\n' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

fn is_whitespace(ch: char) -> bool {
    matches!(ch, '\0' | ' ' | '\t' | '\r' | '\n' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

fn analyze_scalar(scalar: &[char]) -> Analysis {
    if scalar.is_empty() {
        return Analysis {
            empty: true,
            multiline: false,
            allow_flow_plain: false,
            allow_block_plain: true,
            allow_single_quoted: true,
            allow_block: false,
        };
    }
    let mut block_indicators = false;
    let mut flow_indicators = false;
    let mut line_breaks = false;
    let mut special_characters = false;
    let mut leading_space = false;
    let mut leading_break = false;
    let mut trailing_space = false;
    let mut trailing_break = false;
    let mut break_space = false;
    let mut space_break = false;
    if scalar.starts_with(&['-', '-', '-']) || scalar.starts_with(&['.', '.', '.']) {
        block_indicators = true;
        flow_indicators = true;
    }
    let mut preceded_by_whitespace = true;
    let mut followed_by_whitespace = scalar.len() == 1 || is_whitespace(scalar[1]);
    let mut previous_space = false;
    let mut previous_break = false;
    for (index, &ch) in scalar.iter().enumerate() {
        if index == 0 {
            if "#,[]{}&*!|>'\"%@`".contains(ch) {
                flow_indicators = true;
                block_indicators = true;
            }
            if ch == '?' || ch == ':' {
                flow_indicators = true;
                if followed_by_whitespace {
                    block_indicators = true;
                }
            }
            if ch == '-' && followed_by_whitespace {
                flow_indicators = true;
                block_indicators = true;
            }
        } else {
            if ",?[]{}".contains(ch) {
                flow_indicators = true;
            }
            if ch == ':' {
                flow_indicators = true;
                if followed_by_whitespace {
                    block_indicators = true;
                }
            }
            if ch == '#' && preceded_by_whitespace {
                flow_indicators = true;
                block_indicators = true;
            }
        }
        if is_break(ch) {
            line_breaks = true;
        }
        // Without `allow_unicode` everything outside printable ASCII is written as an escape.
        if !(ch == '\n' || (' '..='~').contains(&ch)) {
            special_characters = true;
        }
        if ch == ' ' {
            if index == 0 {
                leading_space = true;
            }
            if index == scalar.len() - 1 {
                trailing_space = true;
            }
            if previous_break {
                break_space = true;
            }
            previous_space = true;
            previous_break = false;
        } else if is_break(ch) {
            if index == 0 {
                leading_break = true;
            }
            if index == scalar.len() - 1 {
                trailing_break = true;
            }
            if previous_space {
                space_break = true;
            }
            previous_space = false;
            previous_break = true;
        } else {
            previous_space = false;
            previous_break = false;
        }
        preceded_by_whitespace = is_whitespace(ch);
        followed_by_whitespace = index + 2 >= scalar.len() || is_whitespace(scalar[index + 2]);
    }
    let mut allow_flow_plain = true;
    let mut allow_block_plain = true;
    let mut allow_single_quoted = true;
    let mut allow_block = true;
    if leading_space || leading_break || trailing_space || trailing_break {
        allow_flow_plain = false;
        allow_block_plain = false;
    }
    if break_space {
        allow_flow_plain = false;
        allow_block_plain = false;
        allow_single_quoted = false;
    }
    if space_break || special_characters {
        allow_flow_plain = false;
        allow_block_plain = false;
        allow_single_quoted = false;
        allow_block = false;
    }
    if line_breaks {
        allow_flow_plain = false;
        allow_block_plain = false;
    }
    if flow_indicators {
        allow_flow_plain = false;
    }
    if block_indicators {
        allow_block_plain = false;
    }
    Analysis {
        empty: false,
        multiline: line_breaks,
        allow_flow_plain,
        allow_block_plain,
        allow_single_quoted,
        allow_block,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Style {
    Plain,
    SingleQuoted,
    DoubleQuoted,
    Literal,
}

/// Where a node stands: the arguments of `Emitter.expect_node`.
#[derive(Clone, Copy, Default)]
struct Context {
    root: bool,
    mapping: bool,
    simple_key: bool,
}

struct Emitter {
    out: String,
    style: DumperStyle,
    flow_style: bool,
    best_width: usize,
    indents: Vec<Option<usize>>,
    indent: Option<usize>,
    flow_level: usize,
    column: usize,
    /// The last thing written is a space or a line start, so an indicator needs no space before it.
    whitespace: bool,
    /// Only indentation has been written on the line.
    indention: bool,
    /// The document ends in a plain scalar and needs `...` to be closed.
    open_ended: bool,
}

impl Emitter {
    fn increase_indent(&mut self, flow: bool, indentless: bool) {
        self.indents.push(self.indent);
        match self.indent {
            None => self.indent = Some(if flow { BEST_INDENT } else { 0 }),
            Some(indent) if !indentless => self.indent = Some(indent + BEST_INDENT),
            Some(_) => {}
        }
    }

    fn pop_indent(&mut self) {
        self.indent = self.indents.pop().flatten();
    }

    fn expect_node(&mut self, node: &Node, context: Context) {
        match node {
            Node::Scalar { tag, text } => self.expect_scalar(*tag, text, context),
            Node::Sequence(items) => {
                if self.flow_level > 0 || self.flow_style || self.style.flow_sequences || items.is_empty() {
                    self.expect_flow_sequence(items);
                } else {
                    self.expect_block_sequence(items, context);
                }
            }
            Node::Mapping(pairs) => {
                if self.flow_level > 0 || self.flow_style || pairs.is_empty() {
                    self.expect_flow_mapping(pairs);
                } else {
                    self.expect_block_mapping(pairs);
                }
            }
        }
    }

    fn expect_scalar(&mut self, tag: ScalarTag, text: &[char], context: Context) {
        let analysis = analyze_scalar(text);
        // The flags of the serializer: the text reads back as its type when plain, and when quoted.
        let as_text: String = text.iter().collect();
        let plain_implicit = resolve_plain(&as_text, false) == tag;
        let quoted_implicit = tag == ScalarTag::Str;
        // The style a representer of the dumper asks for; `safe_dump` asks for none.
        let literal = self.style.literal_multiline_strings && tag == ScalarTag::Str && text.contains(&'\n');
        let style = if literal {
            self.choose_literal_style(&analysis, context)
        } else {
            self.choose_scalar_style(&analysis, plain_implicit, context)
        };
        // `process_tag`: a tag is written only when neither reading gives the type back, which no value does.
        let implicit = if style == Style::Plain {
            plain_implicit
        } else {
            quoted_implicit
        };
        if !implicit {
            self.write_indicator(tag.short_name(), true, false, false);
        }
        self.increase_indent(true, false);
        let split = !context.simple_key;
        match style {
            Style::DoubleQuoted => self.write_double_quoted(text, split),
            Style::SingleQuoted => self.write_single_quoted(text, split),
            Style::Literal => self.write_literal(text),
            Style::Plain => self.write_plain(text, split, context.root),
        }
        self.pop_indent();
    }

    fn choose_scalar_style(&self, analysis: &Analysis, plain_implicit: bool, context: Context) -> Style {
        if plain_implicit
            && !(context.simple_key && (analysis.empty || analysis.multiline))
            && ((self.flow_level > 0 && analysis.allow_flow_plain)
                || (self.flow_level == 0 && analysis.allow_block_plain))
        {
            return Style::Plain;
        }
        if analysis.allow_single_quoted && !(context.simple_key && analysis.multiline) {
            return Style::SingleQuoted;
        }
        Style::DoubleQuoted
    }

    /// `choose_scalar_style` for a scalar the literal style was asked for: outside brackets and simple keys when
    /// its characters allow, else double quotes.
    fn choose_literal_style(&self, analysis: &Analysis, context: Context) -> Style {
        if self.flow_level == 0 && !context.simple_key && analysis.allow_block {
            Style::Literal
        } else {
            Style::DoubleQuoted
        }
    }

    /// Whether a key fits before a `:` on its line; a key that does not is written after `?`.
    fn check_simple_key(&self, node: &Node) -> bool {
        match node {
            Node::Scalar { tag, text } => {
                // PyYAML counts the tag of the node (`!!str`) with the text, written or not.
                let length = tag.short_name().len() + text.len();
                let analysis = analyze_scalar(text);
                length < 128 && !analysis.empty && !analysis.multiline
            }
            Node::Sequence(items) => items.is_empty(),
            Node::Mapping(pairs) => pairs.is_empty(),
        }
    }

    fn expect_flow_sequence(&mut self, items: &[Node]) {
        self.write_indicator("[", true, true, false);
        self.flow_level += 1;
        self.increase_indent(true, false);
        for (index, item) in items.iter().enumerate() {
            if index > 0 {
                self.write_indicator(",", false, false, false);
            }
            if self.column > self.best_width {
                self.write_indent();
            }
            self.expect_node(item, Context::default());
        }
        self.pop_indent();
        self.flow_level -= 1;
        self.write_indicator("]", false, false, false);
    }

    fn expect_flow_mapping(&mut self, pairs: &[(Node, Node)]) {
        self.write_indicator("{", true, true, false);
        self.flow_level += 1;
        self.increase_indent(true, false);
        for (index, (key, value)) in pairs.iter().enumerate() {
            if index > 0 {
                self.write_indicator(",", false, false, false);
            }
            if self.column > self.best_width {
                self.write_indent();
            }
            if self.check_simple_key(key) {
                self.expect_node(
                    key,
                    Context {
                        mapping: true,
                        simple_key: true,
                        ..Context::default()
                    },
                );
                self.write_indicator(":", false, false, false);
            } else {
                self.write_indicator("?", true, false, false);
                self.expect_node(
                    key,
                    Context {
                        mapping: true,
                        ..Context::default()
                    },
                );
                if self.column > self.best_width {
                    self.write_indent();
                }
                self.write_indicator(":", true, false, false);
            }
            self.expect_node(
                value,
                Context {
                    mapping: true,
                    ..Context::default()
                },
            );
        }
        self.pop_indent();
        self.flow_level -= 1;
        self.write_indicator("}", false, false, false);
    }

    fn expect_block_sequence(&mut self, items: &[Node], context: Context) {
        // A sequence that is the value of a key starts under the key, not further in.
        let indentless = context.mapping && !self.indention;
        self.increase_indent(false, indentless);
        for item in items {
            self.write_indent();
            self.write_indicator("-", true, false, true);
            self.expect_node(item, Context::default());
        }
        self.pop_indent();
    }

    fn expect_block_mapping(&mut self, pairs: &[(Node, Node)]) {
        self.increase_indent(false, false);
        for (key, value) in pairs {
            self.write_indent();
            if self.check_simple_key(key) {
                self.expect_node(
                    key,
                    Context {
                        mapping: true,
                        simple_key: true,
                        ..Context::default()
                    },
                );
                self.write_indicator(":", false, false, false);
            } else {
                self.write_indicator("?", true, false, true);
                self.expect_node(
                    key,
                    Context {
                        mapping: true,
                        ..Context::default()
                    },
                );
                self.write_indent();
                self.write_indicator(":", true, false, true);
            }
            self.expect_node(
                value,
                Context {
                    mapping: true,
                    ..Context::default()
                },
            );
        }
        self.pop_indent();
    }

    // Writers.

    fn write(&mut self, text: &[char]) {
        self.column += text.len();
        self.out.extend(text.iter());
    }

    fn write_str(&mut self, text: &str) {
        self.column += text.chars().count();
        self.out.push_str(text);
    }

    fn write_indicator(&mut self, indicator: &str, need_whitespace: bool, whitespace: bool, indention: bool) {
        if need_whitespace && !self.whitespace {
            self.write_str(" ");
        }
        self.whitespace = whitespace;
        self.indention = self.indention && indention;
        self.open_ended = false;
        self.write_str(indicator);
    }

    fn write_indent(&mut self) {
        let indent = self.indent.unwrap_or(0);
        if !self.indention || self.column > indent || (self.column == indent && !self.whitespace) {
            self.write_line_break();
        }
        if self.column < indent {
            self.whitespace = true;
            self.out.push_str(&" ".repeat(indent - self.column));
            self.column = indent;
        }
    }

    fn write_line_break(&mut self) {
        self.whitespace = true;
        self.indention = true;
        self.column = 0;
        self.out.push('\n');
        if self.style.blank_line_at_top_level && self.indents.len() == 1 {
            self.out.push('\n');
        }
    }

    /// The indentation and chomping a block scalar states after its indicator.
    fn determine_block_hints(text: &[char]) -> String {
        let mut hints = String::new();
        if let (Some(&first), Some(&last)) = (text.first(), text.last()) {
            if first == ' ' || is_break(first) {
                hints.push_str(&BEST_INDENT.to_string());
            }
            if !is_break(last) {
                hints.push('-');
            } else if text.len() == 1 || is_break(text[text.len() - 2]) {
                hints.push('+');
            }
        }
        hints
    }

    /// A block scalar that keeps its line breaks. The emitter does not count the columns of its text.
    fn write_literal(&mut self, text: &[char]) {
        let hints = Self::determine_block_hints(text);
        self.write_indicator(&format!("|{hints}"), true, false, false);
        if hints.ends_with('+') {
            self.open_ended = true;
        }
        self.write_line_break();
        let mut breaks = true;
        let mut start = 0;
        for end in 0..=text.len() {
            let ch = text.get(end).copied();
            if breaks {
                if !ch.is_some_and(is_break) {
                    for _ in start..end {
                        self.write_line_break();
                    }
                    if ch.is_some() {
                        self.write_indent();
                    }
                    start = end;
                }
            } else if ch.map_or(true, is_break) {
                self.out.extend(text[start..end].iter());
                if ch.is_none() {
                    self.write_line_break();
                }
                start = end;
            }
            if let Some(ch) = ch {
                breaks = is_break(ch);
            }
        }
    }

    fn write_single_quoted(&mut self, text: &[char], split: bool) {
        self.write_indicator("'", true, false, false);
        let mut spaces = false;
        let mut breaks = false;
        let mut start = 0;
        for end in 0..=text.len() {
            let ch = text.get(end).copied();
            if spaces {
                if ch != Some(' ') {
                    // A single space past the width is where the line is folded.
                    if start + 1 == end && self.column > self.best_width && split && start != 0 && end != text.len() {
                        self.write_indent();
                    } else {
                        self.write(&text[start..end]);
                    }
                    start = end;
                }
            } else if breaks {
                if !ch.is_some_and(is_break) {
                    // A line break inside quotes is a space when read, so one more is written to keep it.
                    if text[start] == '\n' {
                        self.write_line_break();
                    }
                    for _ in start..end {
                        self.write_line_break();
                    }
                    self.write_indent();
                    start = end;
                }
            } else if (ch.is_none() || ch == Some(' ') || ch == Some('\'') || ch.is_some_and(is_break)) && start < end {
                self.write(&text[start..end]);
                start = end;
            }
            if ch == Some('\'') {
                self.write_str("''");
                start = end + 1;
            }
            if let Some(ch) = ch {
                spaces = ch == ' ';
                breaks = is_break(ch);
            }
        }
        self.write_indicator("'", false, false, false);
    }

    fn write_double_quoted(&mut self, text: &[char], split: bool) {
        self.write_indicator("\"", true, false, false);
        let mut start = 0;
        for end in 0..=text.len() {
            let ch = text.get(end).copied();
            let verbatim = ch.is_some_and(|ch| (' '..='~').contains(&ch) && ch != '"' && ch != '\\');
            if !verbatim {
                if start < end {
                    self.write(&text[start..end]);
                    start = end;
                }
                if let Some(ch) = ch {
                    let escape = match ch {
                        '\0' => "\\0".to_string(),
                        '\u{7}' => "\\a".to_string(),
                        '\u{8}' => "\\b".to_string(),
                        '\t' => "\\t".to_string(),
                        '\n' => "\\n".to_string(),
                        '\u{b}' => "\\v".to_string(),
                        '\u{c}' => "\\f".to_string(),
                        '\r' => "\\r".to_string(),
                        '\u{1b}' => "\\e".to_string(),
                        '"' => "\\\"".to_string(),
                        '\\' => "\\\\".to_string(),
                        '\u{85}' => "\\N".to_string(),
                        '\u{a0}' => "\\_".to_string(),
                        '\u{2028}' => "\\L".to_string(),
                        '\u{2029}' => "\\P".to_string(),
                        ch if ch <= '\u{ff}' => format!("\\x{:02X}", ch as u32),
                        ch if ch <= '\u{ffff}' => format!("\\u{:04X}", ch as u32),
                        ch => format!("\\U{:08X}", ch as u32),
                    };
                    self.write_str(&escape);
                    start = end + 1;
                }
            }
            if 0 < end
                && end + 1 < text.len()
                && (ch == Some(' ') || start >= end)
                && self.column + end > self.best_width + start
                && split
            {
                // The line is broken with a `\`; a space that starts the next line is kept by another `\`.
                if start < end {
                    self.write(&text[start..end]);
                    start = end;
                }
                self.write_str("\\");
                self.write_indent();
                self.whitespace = false;
                self.indention = false;
                if text[start] == ' ' {
                    self.write_str("\\");
                }
            }
        }
        self.write_indicator("\"", false, false, false);
    }

    fn write_plain(&mut self, text: &[char], split: bool, root: bool) {
        if root {
            self.open_ended = true;
        }
        if text.is_empty() {
            return;
        }
        if !self.whitespace {
            self.write_str(" ");
        }
        self.whitespace = false;
        self.indention = false;
        // A plain scalar has no line break: a text with one is never written plain.
        let mut spaces = false;
        let mut start = 0;
        for end in 0..=text.len() {
            let ch = text.get(end).copied();
            if spaces {
                if ch != Some(' ') {
                    if start + 1 == end && self.column > self.best_width && split {
                        self.write_indent();
                        self.whitespace = false;
                        self.indention = false;
                    } else {
                        self.write(&text[start..end]);
                    }
                    start = end;
                }
            } else if ch.is_none() || ch == Some(' ') {
                self.write(&text[start..end]);
                start = end;
            }
            spaces = ch == Some(' ');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::yaml::{load, Flavor};

    fn options(sort_keys: bool, default_flow_style: bool, width: usize) -> DumpOptions {
        DumpOptions {
            sort_keys,
            default_flow_style,
            width,
        }
    }

    /// `yaml.safe_dump` of PyYAML 6.0.1 for the value of `source`, with each set of options the builder uses.
    fn check(source: &str, expected: &[(DumpOptions, &str)]) {
        let value = load(source, Flavor::Safe).unwrap();
        for (options, text) in expected {
            assert_eq!(dump(&value, options), *text, "{source:?} with {options:?}");
        }
    }

    /// Block and flow collections, and the style each string needs to read back as a string.
    #[test]
    fn collections_and_scalar_styles() {
        check(
            "{name: node, list: [1, 2.5, true, null, text], nested: {b: {z: 1, a: []}, a: [{k: v, j: [1, 2]}, \
                 [3, [4]]]}, empty: {}, strings: ['', 'yes', '123', '1e3', 'a: b', '#x', \"it's\", \
                 \"multi\\nline\", \"tab\\there\", \"caf\\xE9\", ' lead', '2024-01-31', '- a', '*', $(var x), '~', \
                 '<<', 'a,b', '[x]']}",
            &[
                (
                    DumpOptions::default(),
                    "empty: {}\nlist:\n- 1\n- 2.5\n- true\n- null\n- text\nname: node\nnested:\n  a:\n  - j:\n    - \
                     1\n    - 2\n    k: v\n  - - 3\n    - - 4\n  b:\n    a: []\n    z: 1\nstrings:\n- ''\n- 'yes'\n\
                     - '123'\n- 1e3\n- 'a: b'\n- '#x'\n- it's\n- 'multi\n\n  line'\n- \"tab\\there\"\n- \
                     \"caf\\xE9\"\n- ' lead'\n- '2024-01-31'\n- '- a'\n- '*'\n- $(var x)\n- '~'\n- '<<'\n- a,b\n- \
                     '[x]'\n",
                ),
                (
                    options(false, false, 80),
                    "name: node\nlist:\n- 1\n- 2.5\n- true\n- null\n- text\nnested:\n  b:\n    z: 1\n    a: []\n  \
                     a:\n  - k: v\n    j:\n    - 1\n    - 2\n  - - 3\n    - - 4\nempty: {}\nstrings:\n- ''\n- \
                     'yes'\n- '123'\n- 1e3\n- 'a: b'\n- '#x'\n- it's\n- 'multi\n\n  line'\n- \"tab\\there\"\n- \
                     \"caf\\xE9\"\n- ' lead'\n- '2024-01-31'\n- '- a'\n- '*'\n- $(var x)\n- '~'\n- '<<'\n- a,b\n- \
                     '[x]'\n",
                ),
                (
                    options(false, false, 1000),
                    "name: node\nlist:\n- 1\n- 2.5\n- true\n- null\n- text\nnested:\n  b:\n    z: 1\n    a: []\n  \
                     a:\n  - k: v\n    j:\n    - 1\n    - 2\n  - - 3\n    - - 4\nempty: {}\nstrings:\n- ''\n- \
                     'yes'\n- '123'\n- 1e3\n- 'a: b'\n- '#x'\n- it's\n- 'multi\n\n  line'\n- \"tab\\there\"\n- \
                     \"caf\\xE9\"\n- ' lead'\n- '2024-01-31'\n- '- a'\n- '*'\n- $(var x)\n- '~'\n- '<<'\n- a,b\n- \
                     '[x]'\n",
                ),
                (
                    options(true, true, 1_000_000_000),
                    "{empty: {}, list: [1, 2.5, true, null, text], name: node, nested: {a: [{j: [1, 2], k: v}, [3, \
                     [4]]], b: {a: [], z: 1}}, strings: ['', 'yes', '123', 1e3, 'a: b', '#x', it's, 'multi\n\n      \
                     line', \"tab\\there\", \"caf\\xE9\", ' lead', '2024-01-31', '- a', '*', $(var x), '~', '<<', \
                     'a,b', '[x]']}\n",
                ),
                (
                    options(true, true, 80),
                    "{empty: {}, list: [1, 2.5, true, null, text], name: node, nested: {a: [{j: [1, 2],\n        k: \
                     v}, [3, [4]]], b: {a: [], z: 1}}, strings: ['', 'yes', '123', 1e3, 'a:\n      b', '#x', it's, \
                     'multi\n\n      line', \"tab\\there\", \"caf\\xE9\", ' lead', '2024-01-31', '- a', '*', $(var \
                     x),\n    '~', '<<', 'a,b', '[x]']}\n",
                ),
            ],
        );
    }

    /// Lines folded at the width, and keys too long, empty or of several lines for the `key: value` form.
    #[test]
    fn long_lines_and_keys() {
        check(
            "{\"key\": \"word word word word word word word word word word word word word word word word word \
                 word word word word word word word word word word word word word \", \"list\": [\"value value \
                 value value value value value value value value value value value value value value value value \
                 value value \"], \"quoted\": \"it's it's it's it's it's it's it's it's it's it's it's it's it's \
                 it's it's it's it's it's it's it's it's it's it's it's it's \", \"double\": \"caf\\xE9 caf\\xE9 \
                 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 \
                 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 \", \
                 \"kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk\
                 kkkkkkkkkkkkkkkkkkkkkkkkk\": ! \"1\", \"jjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjj\
                 jjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjj\": ! \"1\", \"\": ! \"2\", ? \
                 \"a\\nb\" : ! \"3\"}",
            &[
                (
                    DumpOptions::default(),
                    "? ''\n: 2\n? 'a\n\n  b'\n: 3\ndouble: \"caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 \
                     caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9\\\n  \\ caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 \
                     caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9\\\n  \\ \"\n\
                     jjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjj\
                     jjjjjjjjjjjjjjjjjjjjjjjjjj: 1\nkey: 'word word word word word word word word word word word \
                     word word word word word\n  word word word word word word word word word word word word word \
                     word '\n? kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk\
                     kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk\n: 1\nlist:\n- 'value value value value value value \
                     value value value value value value value value\n  value value value value value value '\n\
                     quoted: 'it''s it''s it''s it''s it''s it''s it''s it''s it''s it''s it''s it''s it''s\n  \
                     it''s it''s it''s it''s it''s it''s it''s it''s it''s it''s it''s it''s '\n",
                ),
                (
                    options(false, false, 80),
                    "key: 'word word word word word word word word word word word word word word word word\n  word \
                     word word word word word word word word word word word word word '\nlist:\n- 'value value \
                     value value value value value value value value value value value value\n  value value value \
                     value value value '\nquoted: 'it''s it''s it''s it''s it''s it''s it''s it''s it''s it''s \
                     it''s it''s it''s\n  it''s it''s it''s it''s it''s it''s it''s it''s it''s it''s it''s it''s \
                     '\ndouble: \"caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 \
                     caf\\xE9\\\n  \\ caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 \
                     caf\\xE9 caf\\xE9\\\n  \\ \"\n? kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk\
                     kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk\n: 1\n\
                     jjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjj\
                     jjjjjjjjjjjjjjjjjjjjjjjjjj: 1\n? ''\n: 2\n? 'a\n\n  b'\n: 3\n",
                ),
                (
                    options(false, false, 1000),
                    "key: 'word word word word word word word word word word word word word word word word word \
                     word word word word word word word word word word word word word '\nlist:\n- 'value value \
                     value value value value value value value value value value value value value value value \
                     value value value '\nquoted: 'it''s it''s it''s it''s it''s it''s it''s it''s it''s it''s \
                     it''s it''s it''s it''s it''s it''s it''s it''s it''s it''s it''s it''s it''s it''s it''s '\n\
                     double: \"caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 \
                     caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 \
                     caf\\xE9 \"\n? kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk\
                     kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk\n: 1\n\
                     jjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjj\
                     jjjjjjjjjjjjjjjjjjjjjjjjjj: 1\n? ''\n: 2\n? 'a\n\n  b'\n: 3\n",
                ),
                (
                    options(true, true, 1_000_000_000),
                    "{? '' : 2, ? 'a\n\n    b' : 3, double: \"caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 \
                     caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 \
                     caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 \", \
                     jjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjj\
                     jjjjjjjjjjjjjjjjjjjjjjjjjj: 1, key: 'word word word word word word word word word word word \
                     word word word word word word word word word word word word word word word word word word word \
                     ', ? kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk\
                     kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk : 1, list: ['value value value value value value value value \
                     value value value value value value value value value value value value '], quoted: 'it''s \
                     it''s it''s it''s it''s it''s it''s it''s it''s it''s it''s it''s it''s it''s it''s it''s \
                     it''s it''s it''s it''s it''s it''s it''s it''s it''s '}\n",
                ),
                (
                    options(true, true, 80),
                    "{? '' : 2, ? 'a\n\n    b' : 3, double: \"caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 \
                     caf\\xE9 caf\\xE9\\\n    \\ caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 caf\\xE9 \
                     caf\\xE9 caf\\xE9 caf\\xE9\\\n    \\ caf\\xE9 caf\\xE9 \", \
                     jjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjj\
                     jjjjjjjjjjjjjjjjjjjjjjjjjj: 1,\n  key: 'word word word word word word word word word word word \
                     word word word word\n    word word word word word word word word word word word word word word \
                     word ',\n  ? kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk\
                     kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk\n  : 1, list: ['value value value value value value \
                     value value value value value value\n      value value value value value value value value '], \
                     quoted: 'it''s it''s it''s\n    it''s it''s it''s it''s it''s it''s it''s it''s it''s it''s \
                     it''s it''s it''s\n    it''s it''s it''s it''s it''s it''s it''s it''s it''s '}\n",
                ),
            ],
        );
    }

    /// Floats as `repr` writes them, with `.0` put before an exponent so they read back as floats.
    #[test]
    fn numbers() {
        check(
            "[0.0, -0.0, 1.0, 1.0e+16, 1.0e-05, 1.5e-07, 123456.789, .inf, -.inf, 1.0e+100, 0.1, \
                 1000000000000000.0, 9223372036854775807, -9223372036854775808, 913.84796142578125]",
            &[
                (
                    DumpOptions::default(),
                    "- 0.0\n- -0.0\n- 1.0\n- 1.0e+16\n- 1.0e-05\n- 1.5e-07\n- 123456.789\n- .inf\n- -.inf\n- \
                     1.0e+100\n- 0.1\n- 1000000000000000.0\n- 9223372036854775807\n- -9223372036854775808\n- \
                     913.8479614257812\n",
                ),
                (
                    options(false, false, 80),
                    "- 0.0\n- -0.0\n- 1.0\n- 1.0e+16\n- 1.0e-05\n- 1.5e-07\n- 123456.789\n- .inf\n- -.inf\n- \
                     1.0e+100\n- 0.1\n- 1000000000000000.0\n- 9223372036854775807\n- -9223372036854775808\n- \
                     913.8479614257812\n",
                ),
                (
                    options(false, false, 1000),
                    "- 0.0\n- -0.0\n- 1.0\n- 1.0e+16\n- 1.0e-05\n- 1.5e-07\n- 123456.789\n- .inf\n- -.inf\n- \
                     1.0e+100\n- 0.1\n- 1000000000000000.0\n- 9223372036854775807\n- -9223372036854775808\n- \
                     913.8479614257812\n",
                ),
                (
                    options(true, true, 1_000_000_000),
                    "[0.0, -0.0, 1.0, 1.0e+16, 1.0e-05, 1.5e-07, 123456.789, .inf, -.inf, 1.0e+100, 0.1, \
                     1000000000000000.0, 9223372036854775807, -9223372036854775808, 913.8479614257812]\n",
                ),
                (
                    options(true, true, 80),
                    "[0.0, -0.0, 1.0, 1.0e+16, 1.0e-05, 1.5e-07, 123456.789, .inf, -.inf, 1.0e+100, 0.1,\n  \
                     1000000000000000.0, 9223372036854775807, -9223372036854775808, 913.8479614257812]\n",
                ),
            ],
        );
    }

    /// Numbers sort by value and strings by code point.
    #[test]
    fn keys_that_sort() {
        check(
            "{3: c, 1: a, 2.5: b, 0: {b: 1, a: 2, A: 3, _: 4, '10': 5, '9': 6}}",
            &[
                (
                    DumpOptions::default(),
                    "0:\n  '10': 5\n  '9': 6\n  A: 3\n  _: 4\n  a: 2\n  b: 1\n1: a\n2.5: b\n3: c\n",
                ),
                (
                    options(false, false, 80),
                    "3: c\n1: a\n2.5: b\n0:\n  b: 1\n  a: 2\n  A: 3\n  _: 4\n  '10': 5\n  '9': 6\n",
                ),
                (
                    options(false, false, 1000),
                    "3: c\n1: a\n2.5: b\n0:\n  b: 1\n  a: 2\n  A: 3\n  _: 4\n  '10': 5\n  '9': 6\n",
                ),
                (
                    options(true, true, 1_000_000_000),
                    "{0: {'10': 5, '9': 6, A: 3, _: 4, a: 2, b: 1}, 1: a, 2.5: b, 3: c}\n",
                ),
                (
                    options(true, true, 80),
                    "{0: {'10': 5, '9': 6, A: 3, _: 4, a: 2, b: 1}, 1: a, 2.5: b, 3: c}\n",
                ),
            ],
        );
    }

    /// `sorted` raises on keys of mixed types, and PyYAML then keeps the order of the mapping.
    #[test]
    fn keys_python_cannot_compare_keep_their_order() {
        check(
            "{b: 1, 1: a, ~: n, a: {~: only}}",
            &[
                (DumpOptions::default(), "b: 1\n1: a\nnull: n\na:\n  null: only\n"),
                (options(false, false, 80), "b: 1\n1: a\nnull: n\na:\n  null: only\n"),
                (options(false, false, 1000), "b: 1\n1: a\nnull: n\na:\n  null: only\n"),
                (
                    options(true, true, 1_000_000_000),
                    "{b: 1, 1: a, null: n, a: {null: only}}\n",
                ),
                (options(true, true, 80), "{b: 1, 1: a, null: n, a: {null: only}}\n"),
            ],
        );
    }

    /// A document that is one plain scalar is closed with `...`; a collection or a quoted scalar is not.
    #[test]
    fn root_scalars() {
        let cases = [
            ("abc", "abc\n...\n", "[abc]\n"),
            ("''", "''\n", "['']\n"),
            ("~", "null\n...\n", "[null]\n"),
            ("12", "12\n...\n", "[12]\n"),
            ("1.5", "1.5\n...\n", "[1.5]\n"),
            ("[]", "[]\n", "[[]]\n"),
            ("{}", "{}\n", "[{}]\n"),
            ("a b", "a b\n...\n", "[a b]\n"),
            ("'123'", "'123'\n", "['123']\n"),
            ("true", "true\n...\n", "[true]\n"),
            ("[[], {}]", "- []\n- {}\n", "[[[], {}]]\n"),
            (
                "\"word word word word word word word word word word word word word word word word word word word \
                 word word word word word word word word word word word \"",
                "'word word word word word word word word word word word word word word word word word\n  word word \
                 word word word word word word word word word word word '\n",
                "['word word word word word word word word word word word word word word word word word word word \
                 word word word word word word word word word word word ']\n",
            ),
            (".nan", ".nan\n...\n", "[.nan]\n"),
        ];
        for (source, alone, in_list) in cases {
            let value = load(source, Flavor::Safe).unwrap();
            assert_eq!(dump(&value, &DumpOptions::default()), alone, "{source:?}");
            let listed = Value::List(vec![value]);
            assert_eq!(
                dump(&listed, &options(true, true, 1_000_000_000)),
                in_list,
                "[{source:?}]"
            );
        }
    }

    /// A width of 4 or less is not taken, as in PyYAML: the lines are 80 wide.
    #[test]
    fn width_too_small_means_80() {
        let text = "word word word word word word word word word word word word word word word word word word word \
                    word word word word word word word word word word word ";
        let value = Value::Str(text.to_string());
        let expected = "'word word word word word word word word word word word word word word word word word\n  \
                        word word word word word word word word word word word word word '\n";
        assert_eq!(dump(&value, &options(true, false, 4)), expected);
        assert_eq!(dump(&value, &options(true, false, 0)), expected);
        let narrow = "'word word\n  word\n  word\n  word\n  word\n  word\n  word\n  word\n  word\n  word\n  word\n  \
                      word\n  word\n  word\n  word\n  word\n  word\n  word\n  word\n  word\n  word\n  word\n  \
                      word\n  word\n  word\n  word\n  word\n  word\n  word '\n";
        assert_eq!(dump(&value, &options(true, false, 5)), narrow);
    }

    /// `yaml.dump` of PyYAML 6.0.1 with a dumper that writes lists in brackets and a blank line after each
    /// entry of the top collection.
    #[test]
    fn dumper_with_flow_lists_and_blank_lines() {
        let style = DumperStyle {
            flow_sequences: true,
            blank_line_at_top_level: true,
            ..DumperStyle::default()
        };
        let items: Vec<String> = (0..20).map(|index| format!("item{index}")).collect();
        let source = format!(
            "{{a: [1, 2.5, text, {{k: [x, y]}}], b: {{c: [], d: {{}}}}, e: text, f: [{}]}}",
            items.join(", ")
        );
        let value = load(&source, Flavor::Safe).unwrap();
        assert_eq!(
            dump_styled(&value, &options(false, false, 80), &style),
            "a: [1, 2.5, text, {k: [x, y]}]\n\nb:\n  c: []\n  d: {}\n\ne: text\n\nf: [item0, item1, item2, item3, \
             item4, item5, item6, item7, item8, item9, item10,\n  item11, item12, item13, item14, item15, item16, \
             item17, item18, item19]\n"
        );
        let value = load(&format!("[{}, {{a: 1}}]", items.join(", ")), Flavor::Safe).unwrap();
        assert_eq!(
            dump_styled(&value, &options(false, false, 80), &style),
            "[item0, item1, item2, item3, item4, item5, item6, item7, item8, item9, item10, item11,\n\n  item12, \
             item13, item14, item15, item16, item17, item18, item19, {a: 1}]\n"
        );
    }

    /// `yaml.dump` of PyYAML 6.0.1 with a dumper whose representer asks for the literal style for a string that
    /// holds a line feed.
    #[test]
    fn dumper_with_literal_strings() {
        let style = DumperStyle {
            literal_multiline_strings: true,
            ..DumperStyle::default()
        };
        let source =
            "{a: \"x\\ny\\n\", b: \"x\\ny\", c: \"x\\n\\n\", d: \" lead\\nrest\\n\", e: \"trail \\nrest\\n\", f: \
                      \"caf\\xE9\\nrest\\n\", g: [\"x\\ny\\n\"], \"k\\ney\": 1, h: \"\\n\", i: \"one line\", j: {n: \
                      \"<a>\\n  <b/>\\n</a>\\n\"}, l: \"\\nx\\n\", m: \"a\\n\\n\\nb\\n\\n\"}";
        let value = load(source, Flavor::Safe).unwrap();
        assert_eq!(
            dump_styled(&value, &options(false, false, 1000), &style),
            "a: |\n  x\n  y\nb: |-\n  x\n  y\nc: |+\n  x\n\nd: |2\n   lead\n  rest\ne: \"trail \\nrest\\n\"\nf: \
             \"caf\\xE9\\nrest\\n\"\ng:\n- |\n  x\n  y\n? |-\n  k\n  ey\n: 1\nh: |2+\n\ni: one line\nj:\n  n: |\n    \
             <a>\n      <b/>\n    </a>\nl: |2\n\n  x\nm: |+\n  a\n\n\n  b\n\n...\n"
        );
        for (root, text) in [("x\ny\n", "|\n  x\n  y\n"), ("x\n\n", "|+\n  x\n\n...\n")] {
            assert_eq!(
                dump_styled(&Value::Str(root.to_string()), &options(false, false, 1000), &style),
                text
            );
        }
        // Without the style a text with line feeds is quoted, as `safe_dump` writes it.
        assert_eq!(
            dump(&Value::Str("x\ny\n".to_string()), &options(false, false, 1000)),
            "'x\n\n  y\n\n  '\n"
        );
    }
}
