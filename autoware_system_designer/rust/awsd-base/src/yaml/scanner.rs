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

//! Tokens of a YAML stream: a port of PyYAML's reader and scanner.
//!
//! PyYAML reads YAML 1.1 with rules of its own (what may start a plain scalar, how far a quoted scalar may be
//! indented, where a simple key ends). A document it accepts must be accepted here and read the same, and the
//! place of every token must be the place PyYAML reports, so the functions below follow `scanner.py` one for
//! one and keep its names.

use std::collections::VecDeque;

use super::YamlError;
use crate::pyfmt;

/// Place in the stream, counted from 0 as PyYAML counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) struct Pos {
    pub index: usize,
    pub line: usize,
    pub column: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TokenId {
    StreamStart,
    StreamEnd,
    Directive,
    DocumentStart,
    DocumentEnd,
    BlockSequenceStart,
    BlockMappingStart,
    BlockEnd,
    FlowSequenceStart,
    FlowMappingStart,
    FlowSequenceEnd,
    FlowMappingEnd,
    Key,
    Value,
    BlockEntry,
    FlowEntry,
    Alias,
    Anchor,
    Tag,
    Scalar,
}

impl TokenId {
    /// Name of the token in a message, as PyYAML's `Token.id`.
    pub(crate) fn name(self) -> &'static str {
        match self {
            TokenId::StreamStart => "<stream start>",
            TokenId::StreamEnd => "<stream end>",
            TokenId::Directive => "<directive>",
            TokenId::DocumentStart => "<document start>",
            TokenId::DocumentEnd => "<document end>",
            TokenId::BlockSequenceStart => "<block sequence start>",
            TokenId::BlockMappingStart => "<block mapping start>",
            TokenId::BlockEnd => "<block end>",
            TokenId::FlowSequenceStart => "[",
            TokenId::FlowMappingStart => "{",
            TokenId::FlowSequenceEnd => "]",
            TokenId::FlowMappingEnd => "}",
            TokenId::Key => "?",
            TokenId::Value => ":",
            TokenId::BlockEntry => "-",
            TokenId::FlowEntry => ",",
            TokenId::Alias => "<alias>",
            TokenId::Anchor => "<anchor>",
            TokenId::Tag => "<tag>",
            TokenId::Scalar => "<scalar>",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TokenData {
    None,
    /// `%YAML`: the version it names.
    YamlDirective(u64, u64),
    /// `%TAG`: handle and prefix.
    TagDirective(String, String),
    /// Name of an alias or an anchor.
    Name(String),
    /// Handle, if any, and suffix of a tag.
    Tag(Option<String>, String),
    Scalar {
        value: String,
        plain: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Token {
    pub id: TokenId,
    pub start: Pos,
    pub end: Pos,
    pub data: TokenData,
}

/// A scalar or a flow collection that may turn out to be a key, once a `:` follows on its line.
#[derive(Clone, Copy, Debug)]
struct SimpleKey {
    token_number: usize,
    required: bool,
    index: usize,
    line: usize,
    column: i64,
    mark: Pos,
}

pub(crate) struct Scanner {
    /// Characters of the stream, ended by a NUL as PyYAML ends its buffer.
    buffer: Vec<char>,
    pointer: usize,
    line: usize,
    column: usize,
    done: bool,
    flow_level: usize,
    tokens: VecDeque<Token>,
    tokens_taken: usize,
    indent: i64,
    indents: Vec<i64>,
    allow_simple_key: bool,
    /// Read the stream as libyaml 0.2.5 does where it differs from PyYAML's scanner.
    libyaml: bool,
    /// Possible simple key of each flow level, in the order they were saved.
    possible_simple_keys: Vec<(usize, SimpleKey)>,
}

type Scan<T> = Result<T, YamlError>;

/// `'\0 \t\r\n\x85\u2028\u2029'`: what ends a word.
fn is_blank_or_break(ch: char) -> bool {
    matches!(ch, '\0' | ' ' | '\t' | '\r' | '\n' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

/// `'\0 \r\n\x85\u2028\u2029'`: as above without the tab, which PyYAML leaves out in some places.
fn is_space_or_break(ch: char) -> bool {
    matches!(ch, '\0' | ' ' | '\r' | '\n' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

/// `'\0\r\n\x85\u2028\u2029'`: what ends a line.
fn is_break_or_end(ch: char) -> bool {
    matches!(ch, '\0' | '\r' | '\n' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

/// `'\r\n\x85\u2028\u2029'`.
fn is_break(ch: char) -> bool {
    matches!(ch, '\r' | '\n' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

fn is_word_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '-' || ch == '_'
}

fn repr(ch: char) -> String {
    pyfmt::str_repr(&ch.to_string())
}

impl Scanner {
    /// Scanner of `text`, as PyYAML's or, with `libyaml`, as the one of libyaml, which PyYAML's C loader uses.
    ///
    /// The two differ where a document is unusual. libyaml takes a tab for a blank wherever it cannot be
    /// indentation (after a value, before a comment, between the words of a plain scalar), where PyYAML fails;
    /// it lets a `?` stand inside a plain scalar in brackets (`{url: http://host/path?x=1}`); it skips a byte
    /// order mark at the start of any line and counts one elsewhere as a column; and it places the end of a
    /// stream that has no final line break on a new line.
    pub(crate) fn new(text: &str, libyaml: bool) -> Scan<Self> {
        check_printable(text)?;
        let mut buffer: Vec<char> = text.chars().collect();
        buffer.push('\0');
        let mut scanner = Scanner {
            buffer,
            pointer: 0,
            line: 0,
            column: 0,
            done: false,
            flow_level: 0,
            tokens: VecDeque::new(),
            tokens_taken: 0,
            indent: -1,
            indents: Vec::new(),
            allow_simple_key: true,
            libyaml,
            possible_simple_keys: Vec::new(),
        };
        let mark = scanner.get_mark();
        scanner.push(TokenId::StreamStart, mark, mark);
        Ok(scanner)
    }

    pub(crate) fn buffer(&self) -> &[char] {
        &self.buffer
    }

    /// Space, or a tab where libyaml takes one for a blank.
    fn is_blank(&self, ch: char) -> bool {
        ch == ' ' || (self.libyaml && ch == '\t')
    }

    /// What may follow a directive, a tag or the header of a block scalar.
    fn is_blank_or_end(&self, ch: char) -> bool {
        is_space_or_break(ch) || (self.libyaml && ch == '\t')
    }

    // Reader.

    fn peek(&self, index: usize) -> char {
        self.buffer.get(self.pointer + index).copied().unwrap_or('\0')
    }

    fn prefix(&self, length: usize) -> String {
        let end = (self.pointer + length).min(self.buffer.len());
        self.buffer[self.pointer..end].iter().collect()
    }

    fn prefix_is(&self, text: &str) -> bool {
        text.chars()
            .enumerate()
            .all(|(offset, ch)| self.buffer.get(self.pointer + offset) == Some(&ch))
    }

    fn forward(&mut self, length: usize) {
        for _ in 0..length {
            let Some(&ch) = self.buffer.get(self.pointer) else {
                return;
            };
            self.pointer += 1;
            if matches!(ch, '\n' | '\u{85}' | '\u{2028}' | '\u{2029}') || (ch == '\r' && self.peek(0) != '\n') {
                self.line += 1;
                self.column = 0;
            } else if ch != '\u{feff}' || (self.libyaml && self.pointer > 1) {
                // PyYAML counts no column for a byte order mark; libyaml only for the one that starts the stream.
                self.column += 1;
            }
        }
    }

    fn get_mark(&self) -> Pos {
        Pos {
            index: self.pointer,
            line: self.line,
            column: self.column,
        }
    }

    fn error(&self, context: Option<&str>, context_mark: Option<Pos>, problem: &str) -> YamlError {
        YamlError::marked(&self.buffer, context, context_mark, problem, self.get_mark())
    }

    fn push(&mut self, id: TokenId, start: Pos, end: Pos) {
        self.tokens.push_back(Token {
            id,
            start,
            end,
            data: TokenData::None,
        });
    }

    // Token access.

    pub(crate) fn check_token(&mut self, choices: &[TokenId]) -> Scan<bool> {
        Ok(self
            .peek_token()?
            .is_some_and(|token| choices.is_empty() || choices.contains(&token.id)))
    }

    pub(crate) fn peek_token(&mut self) -> Scan<Option<&Token>> {
        while self.need_more_tokens()? {
            self.fetch_more_tokens()?;
        }
        Ok(self.tokens.front())
    }

    pub(crate) fn get_token(&mut self) -> Scan<Option<Token>> {
        while self.need_more_tokens()? {
            self.fetch_more_tokens()?;
        }
        let token = self.tokens.pop_front();
        if token.is_some() {
            self.tokens_taken += 1;
        }
        Ok(token)
    }

    fn need_more_tokens(&mut self) -> Scan<bool> {
        if self.done {
            return Ok(false);
        }
        if self.tokens.is_empty() {
            return Ok(true);
        }
        // The current token may be a potential simple key, so the tokens up to its `:` are needed.
        self.stale_possible_simple_keys()?;
        Ok(self.next_possible_simple_key() == Some(self.tokens_taken))
    }

    fn fetch_more_tokens(&mut self) -> Scan<()> {
        self.scan_to_next_token();
        self.stale_possible_simple_keys()?;
        self.unwind_indent(self.column as i64);
        let ch = self.peek(0);
        match ch {
            '\0' => self.fetch_stream_end(),
            '%' if self.column == 0 => self.fetch_directive(),
            '-' if self.check_document_indicator("---") => self.fetch_document_indicator(TokenId::DocumentStart),
            '.' if self.check_document_indicator("...") => self.fetch_document_indicator(TokenId::DocumentEnd),
            '[' => self.fetch_flow_collection_start(TokenId::FlowSequenceStart),
            '{' => self.fetch_flow_collection_start(TokenId::FlowMappingStart),
            ']' => self.fetch_flow_collection_end(TokenId::FlowSequenceEnd),
            '}' => self.fetch_flow_collection_end(TokenId::FlowMappingEnd),
            ',' => self.fetch_flow_entry(),
            '-' if is_blank_or_break(self.peek(1)) => self.fetch_block_entry(),
            '?' if self.flow_level > 0 || is_blank_or_break(self.peek(1)) => self.fetch_key(),
            ':' if self.flow_level > 0 || is_blank_or_break(self.peek(1)) => self.fetch_value(),
            '*' => self.fetch_anchor(TokenId::Alias),
            '&' => self.fetch_anchor(TokenId::Anchor),
            '!' => self.fetch_tag(),
            '|' if self.flow_level == 0 => self.fetch_block_scalar(false),
            '>' if self.flow_level == 0 => self.fetch_block_scalar(true),
            '\'' => self.fetch_flow_scalar(false),
            '"' => self.fetch_flow_scalar(true),
            _ if self.check_plain() => self.fetch_plain(),
            _ => Err(self.error(
                Some("while scanning for the next token"),
                None,
                &format!("found character {} that cannot start any token", repr(ch)),
            )),
        }
    }

    // Simple keys.

    fn next_possible_simple_key(&self) -> Option<usize> {
        self.possible_simple_keys.iter().map(|(_, key)| key.token_number).min()
    }

    /// Drop the possible simple keys that can no longer be keys: a key is on one line and within 1024 characters.
    fn stale_possible_simple_keys(&mut self) -> Scan<()> {
        let mut position = 0;
        while position < self.possible_simple_keys.len() {
            let key = self.possible_simple_keys[position].1;
            if key.line != self.line || self.pointer - key.index > 1024 {
                if key.required {
                    return Err(self.error(
                        Some("while scanning a simple key"),
                        Some(key.mark),
                        "could not find expected ':'",
                    ));
                }
                self.possible_simple_keys.remove(position);
            } else {
                position += 1;
            }
        }
        Ok(())
    }

    fn save_possible_simple_key(&mut self) -> Scan<()> {
        let required = self.flow_level == 0 && self.indent == self.column as i64;
        if self.allow_simple_key {
            self.remove_possible_simple_key()?;
            let token_number = self.tokens_taken + self.tokens.len();
            let key = SimpleKey {
                token_number,
                required,
                index: self.pointer,
                line: self.line,
                column: self.column as i64,
                mark: self.get_mark(),
            };
            self.possible_simple_keys.push((self.flow_level, key));
        }
        Ok(())
    }

    fn remove_possible_simple_key(&mut self) -> Scan<()> {
        if let Some(position) = self
            .possible_simple_keys
            .iter()
            .position(|(level, _)| *level == self.flow_level)
        {
            let key = self.possible_simple_keys[position].1;
            if key.required {
                return Err(self.error(
                    Some("while scanning a simple key"),
                    Some(key.mark),
                    "could not find expected ':'",
                ));
            }
            self.possible_simple_keys.remove(position);
        }
        Ok(())
    }

    // Indentation.

    fn unwind_indent(&mut self, column: i64) {
        if self.flow_level > 0 {
            return;
        }
        while self.indent > column {
            let mark = self.get_mark();
            self.indent = self.indents.pop().unwrap_or(-1);
            self.push(TokenId::BlockEnd, mark, mark);
        }
    }

    fn add_indent(&mut self, column: i64) -> bool {
        if self.indent < column {
            self.indents.push(self.indent);
            self.indent = column;
            return true;
        }
        false
    }

    // Fetchers.

    fn fetch_stream_end(&mut self) -> Scan<()> {
        if self.libyaml && self.column != 0 {
            self.column = 0;
            self.line += 1;
        }
        self.unwind_indent(-1);
        self.remove_possible_simple_key()?;
        self.allow_simple_key = false;
        self.possible_simple_keys.clear();
        let mark = self.get_mark();
        self.push(TokenId::StreamEnd, mark, mark);
        self.done = true;
        Ok(())
    }

    fn fetch_directive(&mut self) -> Scan<()> {
        self.unwind_indent(-1);
        self.remove_possible_simple_key()?;
        self.allow_simple_key = false;
        let token = self.scan_directive()?;
        self.tokens.push_back(token);
        Ok(())
    }

    fn fetch_document_indicator(&mut self, id: TokenId) -> Scan<()> {
        self.unwind_indent(-1);
        self.remove_possible_simple_key()?;
        self.allow_simple_key = false;
        let start = self.get_mark();
        self.forward(3);
        let end = self.get_mark();
        self.push(id, start, end);
        Ok(())
    }

    fn fetch_flow_collection_start(&mut self, id: TokenId) -> Scan<()> {
        self.save_possible_simple_key()?;
        self.flow_level += 1;
        self.allow_simple_key = true;
        let start = self.get_mark();
        self.forward(1);
        let end = self.get_mark();
        self.push(id, start, end);
        Ok(())
    }

    fn fetch_flow_collection_end(&mut self, id: TokenId) -> Scan<()> {
        self.remove_possible_simple_key()?;
        // PyYAML lets the level go below zero for a stray bracket and fails in the parser; so does this.
        self.flow_level = self.flow_level.saturating_sub(1);
        self.allow_simple_key = false;
        let start = self.get_mark();
        self.forward(1);
        let end = self.get_mark();
        self.push(id, start, end);
        Ok(())
    }

    fn fetch_flow_entry(&mut self) -> Scan<()> {
        self.allow_simple_key = true;
        self.remove_possible_simple_key()?;
        let start = self.get_mark();
        self.forward(1);
        let end = self.get_mark();
        self.push(TokenId::FlowEntry, start, end);
        Ok(())
    }

    fn fetch_block_entry(&mut self) -> Scan<()> {
        if self.flow_level == 0 {
            if !self.allow_simple_key {
                return Err(self.error(None, None, "sequence entries are not allowed here"));
            }
            if self.add_indent(self.column as i64) {
                let mark = self.get_mark();
                self.push(TokenId::BlockSequenceStart, mark, mark);
            }
        }
        self.allow_simple_key = true;
        self.remove_possible_simple_key()?;
        let start = self.get_mark();
        self.forward(1);
        let end = self.get_mark();
        self.push(TokenId::BlockEntry, start, end);
        Ok(())
    }

    fn fetch_key(&mut self) -> Scan<()> {
        if self.flow_level == 0 {
            if !self.allow_simple_key {
                return Err(self.error(None, None, "mapping keys are not allowed here"));
            }
            if self.add_indent(self.column as i64) {
                let mark = self.get_mark();
                self.push(TokenId::BlockMappingStart, mark, mark);
            }
        }
        self.allow_simple_key = self.flow_level == 0;
        self.remove_possible_simple_key()?;
        let start = self.get_mark();
        self.forward(1);
        let end = self.get_mark();
        self.push(TokenId::Key, start, end);
        Ok(())
    }

    fn fetch_value(&mut self) -> Scan<()> {
        if let Some(position) = self
            .possible_simple_keys
            .iter()
            .position(|(level, _)| *level == self.flow_level)
        {
            // The scalar or collection saved for this level is a key: its tokens go in ahead of it.
            let (_, key) = self.possible_simple_keys.remove(position);
            let at = key.token_number - self.tokens_taken;
            self.tokens.insert(
                at,
                Token {
                    id: TokenId::Key,
                    start: key.mark,
                    end: key.mark,
                    data: TokenData::None,
                },
            );
            if self.flow_level == 0 && self.add_indent(key.column) {
                self.tokens.insert(
                    at,
                    Token {
                        id: TokenId::BlockMappingStart,
                        start: key.mark,
                        end: key.mark,
                        data: TokenData::None,
                    },
                );
            }
            self.allow_simple_key = false;
        } else {
            if self.flow_level == 0 {
                if !self.allow_simple_key {
                    return Err(self.error(None, None, "mapping values are not allowed here"));
                }
                if self.add_indent(self.column as i64) {
                    let mark = self.get_mark();
                    self.push(TokenId::BlockMappingStart, mark, mark);
                }
            }
            self.allow_simple_key = self.flow_level == 0;
            self.remove_possible_simple_key()?;
        }
        let start = self.get_mark();
        self.forward(1);
        let end = self.get_mark();
        self.push(TokenId::Value, start, end);
        Ok(())
    }

    fn fetch_anchor(&mut self, id: TokenId) -> Scan<()> {
        self.save_possible_simple_key()?;
        self.allow_simple_key = false;
        let token = self.scan_anchor(id)?;
        self.tokens.push_back(token);
        Ok(())
    }

    fn fetch_tag(&mut self) -> Scan<()> {
        self.save_possible_simple_key()?;
        self.allow_simple_key = false;
        let token = self.scan_tag()?;
        self.tokens.push_back(token);
        Ok(())
    }

    fn fetch_block_scalar(&mut self, folded: bool) -> Scan<()> {
        self.allow_simple_key = true;
        self.remove_possible_simple_key()?;
        let token = self.scan_block_scalar(folded)?;
        self.tokens.push_back(token);
        Ok(())
    }

    fn fetch_flow_scalar(&mut self, double: bool) -> Scan<()> {
        self.save_possible_simple_key()?;
        self.allow_simple_key = false;
        let token = self.scan_flow_scalar(double)?;
        self.tokens.push_back(token);
        Ok(())
    }

    fn fetch_plain(&mut self) -> Scan<()> {
        self.save_possible_simple_key()?;
        self.allow_simple_key = false;
        let token = self.scan_plain()?;
        self.tokens.push_back(token);
        Ok(())
    }

    // Checkers.

    fn check_document_indicator(&self, indicator: &str) -> bool {
        self.column == 0 && self.prefix_is(indicator) && is_blank_or_break(self.peek(3))
    }

    fn check_plain(&self) -> bool {
        let ch = self.peek(0);
        !(is_blank_or_break(ch) || "-?:,[]{}#&*!|>'\"%@`".contains(ch))
            || (!is_blank_or_break(self.peek(1)) && (ch == '-' || (self.flow_level == 0 && (ch == '?' || ch == ':'))))
    }

    // Scanners.

    fn scan_to_next_token(&mut self) {
        if self.pointer == 0 && self.peek(0) == '\u{feff}' {
            self.forward(1);
        }
        loop {
            if self.libyaml && self.column == 0 && self.pointer > 0 && self.peek(0) == '\u{feff}' {
                self.forward(1);
            }
            // libyaml takes a tab for a blank inside brackets and where no key can start.
            while self.peek(0) == ' '
                || (self.peek(0) == '\t' && self.is_blank('\t') && (self.flow_level > 0 || !self.allow_simple_key))
            {
                self.forward(1);
            }
            if self.peek(0) == '#' {
                while !is_break_or_end(self.peek(0)) {
                    self.forward(1);
                }
            }
            if self.scan_line_break().is_some() {
                if self.flow_level == 0 {
                    self.allow_simple_key = true;
                }
            } else {
                break;
            }
        }
    }

    fn scan_directive(&mut self) -> Scan<Token> {
        let start = self.get_mark();
        self.forward(1);
        let name = self.scan_directive_name(start)?;
        let (data, end) = match name.as_str() {
            "YAML" => {
                let (major, minor) = self.scan_yaml_directive_value(start)?;
                (TokenData::YamlDirective(major, minor), self.get_mark())
            }
            "TAG" => {
                let (handle, prefix) = self.scan_tag_directive_value(start)?;
                (TokenData::TagDirective(handle, prefix), self.get_mark())
            }
            _ => {
                let end = self.get_mark();
                while !is_break_or_end(self.peek(0)) {
                    self.forward(1);
                }
                (TokenData::None, end)
            }
        };
        self.scan_directive_ignored_line(start)?;
        Ok(Token {
            id: TokenId::Directive,
            start,
            end,
            data,
        })
    }

    fn scan_directive_name(&mut self, start: Pos) -> Scan<String> {
        let mut length = 0;
        while is_word_char(self.peek(length)) {
            length += 1;
        }
        let context = Some("while scanning a directive");
        if length == 0 {
            let problem = format!(
                "expected alphabetic or numeric character, but found {}",
                repr(self.peek(0))
            );
            return Err(self.error(context, Some(start), &problem));
        }
        let value = self.prefix(length);
        self.forward(length);
        let ch = self.peek(0);
        if !self.is_blank_or_end(ch) {
            let problem = format!("expected alphabetic or numeric character, but found {}", repr(ch));
            return Err(self.error(context, Some(start), &problem));
        }
        Ok(value)
    }

    fn scan_yaml_directive_value(&mut self, start: Pos) -> Scan<(u64, u64)> {
        while self.is_blank(self.peek(0)) {
            self.forward(1);
        }
        let context = Some("while scanning a directive");
        let major = self.scan_yaml_directive_number(start)?;
        if self.peek(0) != '.' {
            let problem = format!("expected a digit or '.', but found {}", repr(self.peek(0)));
            return Err(self.error(context, Some(start), &problem));
        }
        self.forward(1);
        let minor = self.scan_yaml_directive_number(start)?;
        if !self.is_blank_or_end(self.peek(0)) {
            let problem = format!("expected a digit or ' ', but found {}", repr(self.peek(0)));
            return Err(self.error(context, Some(start), &problem));
        }
        Ok((major, minor))
    }

    fn scan_yaml_directive_number(&mut self, start: Pos) -> Scan<u64> {
        let ch = self.peek(0);
        if !ch.is_ascii_digit() {
            let problem = format!("expected a digit, but found {}", repr(ch));
            return Err(self.error(Some("while scanning a directive"), Some(start), &problem));
        }
        let mut length = 0;
        while self.peek(length).is_ascii_digit() {
            length += 1;
        }
        let value = self.prefix(length).parse().unwrap_or(u64::MAX);
        self.forward(length);
        Ok(value)
    }

    fn scan_tag_directive_value(&mut self, start: Pos) -> Scan<(String, String)> {
        while self.is_blank(self.peek(0)) {
            self.forward(1);
        }
        let handle = self.scan_tag_handle("directive", start)?;
        let ch = self.peek(0);
        if !self.is_blank(ch) {
            let problem = format!("expected ' ', but found {}", repr(ch));
            return Err(self.error(Some("while scanning a directive"), Some(start), &problem));
        }
        while self.is_blank(self.peek(0)) {
            self.forward(1);
        }
        let prefix = self.scan_tag_uri("directive", start)?;
        let ch = self.peek(0);
        if !self.is_blank_or_end(ch) {
            let problem = format!("expected ' ', but found {}", repr(ch));
            return Err(self.error(Some("while scanning a directive"), Some(start), &problem));
        }
        Ok((handle, prefix))
    }

    fn scan_directive_ignored_line(&mut self, start: Pos) -> Scan<()> {
        while self.is_blank(self.peek(0)) {
            self.forward(1);
        }
        if self.peek(0) == '#' {
            while !is_break_or_end(self.peek(0)) {
                self.forward(1);
            }
        }
        let ch = self.peek(0);
        if !is_break_or_end(ch) {
            let problem = format!("expected a comment or a line break, but found {}", repr(ch));
            return Err(self.error(Some("while scanning a directive"), Some(start), &problem));
        }
        self.scan_line_break();
        Ok(())
    }

    fn scan_anchor(&mut self, id: TokenId) -> Scan<Token> {
        let start = self.get_mark();
        let context = if self.peek(0) == '*' {
            "while scanning an alias"
        } else {
            "while scanning an anchor"
        };
        self.forward(1);
        let mut length = 0;
        while is_word_char(self.peek(length)) {
            length += 1;
        }
        if length == 0 {
            let problem = format!(
                "expected alphabetic or numeric character, but found {}",
                repr(self.peek(0))
            );
            return Err(self.error(Some(context), Some(start), &problem));
        }
        let value = self.prefix(length);
        self.forward(length);
        let ch = self.peek(0);
        if !(is_blank_or_break(ch) || "?:,]}%@`".contains(ch)) {
            let problem = format!("expected alphabetic or numeric character, but found {}", repr(ch));
            return Err(self.error(Some(context), Some(start), &problem));
        }
        let end = self.get_mark();
        Ok(Token {
            id,
            start,
            end,
            data: TokenData::Name(value),
        })
    }

    fn scan_tag(&mut self) -> Scan<Token> {
        let start = self.get_mark();
        let mut ch = self.peek(1);
        let (handle, suffix) = if ch == '<' {
            self.forward(2);
            let suffix = self.scan_tag_uri("tag", start)?;
            if self.peek(0) != '>' {
                let problem = format!("expected '>', but found {}", repr(self.peek(0)));
                return Err(self.error(Some("while parsing a tag"), Some(start), &problem));
            }
            self.forward(1);
            (None, suffix)
        } else if is_blank_or_break(ch) {
            self.forward(1);
            (None, "!".to_string())
        } else {
            let mut length = 1;
            let mut use_handle = false;
            while !is_space_or_break(ch) {
                if ch == '!' {
                    use_handle = true;
                    break;
                }
                length += 1;
                ch = self.peek(length);
            }
            let handle = if use_handle {
                self.scan_tag_handle("tag", start)?
            } else {
                self.forward(1);
                "!".to_string()
            };
            (Some(handle), self.scan_tag_uri("tag", start)?)
        };
        let ch = self.peek(0);
        // libyaml also lets a comma follow a tag in brackets: the node is empty.
        if !(self.is_blank_or_end(ch) || (self.libyaml && self.flow_level > 0 && ch == ',')) {
            let problem = format!("expected ' ', but found {}", repr(ch));
            return Err(self.error(Some("while scanning a tag"), Some(start), &problem));
        }
        let end = self.get_mark();
        Ok(Token {
            id: TokenId::Tag,
            start,
            end,
            data: TokenData::Tag(handle, suffix),
        })
    }

    fn scan_block_scalar(&mut self, folded: bool) -> Scan<Token> {
        let mut chunks = String::new();
        let start = self.get_mark();
        self.forward(1);
        let (chomping, increment) = self.scan_block_scalar_indicators(start)?;
        self.scan_block_scalar_ignored_line(start)?;
        let min_indent = (self.indent + 1).max(1) as usize;
        let (indent, mut breaks, mut end) = match increment {
            None => {
                let (breaks, max_indent, end) = self.scan_block_scalar_indentation(start)?;
                (min_indent.max(max_indent), breaks, end)
            }
            Some(increment) => {
                let indent = min_indent + increment - 1;
                let (breaks, end) = self.scan_block_scalar_breaks(indent, start)?;
                (indent, breaks, end)
            }
        };
        let mut line_break = String::new();
        while self.column == indent && self.peek(0) != '\0' {
            chunks.push_str(&breaks);
            let leading_non_space = !matches!(self.peek(0), ' ' | '\t');
            let mut length = 0;
            while !is_break_or_end(self.peek(length)) {
                length += 1;
            }
            chunks.push_str(&self.prefix(length));
            self.forward(length);
            line_break = self.scan_line_break().map(String::from).unwrap_or_default();
            (breaks, end) = self.scan_block_scalar_breaks(indent, start)?;
            if self.column == indent && self.peek(0) != '\0' {
                // A folded line break between two lines that start no further in becomes a space.
                if folded && line_break == "\n" && leading_non_space && !matches!(self.peek(0), ' ' | '\t') {
                    if breaks.is_empty() {
                        chunks.push(' ');
                    }
                } else {
                    chunks.push_str(&line_break);
                }
            } else {
                break;
            }
        }
        if chomping != Some(false) {
            chunks.push_str(&line_break);
        }
        if chomping == Some(true) {
            chunks.push_str(&breaks);
        }
        Ok(Token {
            id: TokenId::Scalar,
            start,
            end,
            data: TokenData::Scalar {
                value: chunks,
                plain: false,
            },
        })
    }

    /// Chomping (`+` keeps the trailing breaks, `-` drops them) and the indentation a block scalar states.
    fn scan_block_scalar_indicators(&mut self, start: Pos) -> Scan<(Option<bool>, Option<usize>)> {
        let mut chomping = None;
        let mut increment = None;
        let context = Some("while scanning a block scalar");
        let zero = "expected indentation indicator in the range 1-9, but found 0";
        let mut ch = self.peek(0);
        if ch == '+' || ch == '-' {
            chomping = Some(ch == '+');
            self.forward(1);
            ch = self.peek(0);
            if let Some(digit) = ch.to_digit(10) {
                if digit == 0 {
                    return Err(self.error(context, Some(start), zero));
                }
                increment = Some(digit as usize);
                self.forward(1);
            }
        } else if let Some(digit) = ch.to_digit(10) {
            if digit == 0 {
                return Err(self.error(context, Some(start), zero));
            }
            increment = Some(digit as usize);
            self.forward(1);
            ch = self.peek(0);
            if ch == '+' || ch == '-' {
                chomping = Some(ch == '+');
                self.forward(1);
            }
        }
        let ch = self.peek(0);
        // libyaml asks for no blank here: a comment may follow the header at once (`>#text`).
        if !self.libyaml && !is_space_or_break(ch) {
            let problem = format!("expected chomping or indentation indicators, but found {}", repr(ch));
            return Err(self.error(context, Some(start), &problem));
        }
        Ok((chomping, increment))
    }

    fn scan_block_scalar_ignored_line(&mut self, start: Pos) -> Scan<()> {
        while self.is_blank(self.peek(0)) {
            self.forward(1);
        }
        if self.peek(0) == '#' {
            while !is_break_or_end(self.peek(0)) {
                self.forward(1);
            }
        }
        let ch = self.peek(0);
        if !is_break_or_end(ch) {
            let problem = format!("expected a comment or a line break, but found {}", repr(ch));
            return Err(self.error(Some("while scanning a block scalar"), Some(start), &problem));
        }
        self.scan_line_break();
        Ok(())
    }

    /// libyaml refuses a tab where the indentation of a block scalar is expected; PyYAML takes it for text.
    fn check_block_scalar_tab(&self, start: Pos) -> Scan<()> {
        if self.libyaml && self.peek(0) == '\t' {
            let problem = "found a tab character where an indentation space is expected";
            return Err(self.error(Some("while scanning a block scalar"), Some(start), problem));
        }
        Ok(())
    }

    fn scan_block_scalar_indentation(&mut self, start: Pos) -> Scan<(String, usize, Pos)> {
        let mut chunks = String::new();
        let mut max_indent = 0;
        let mut end = self.get_mark();
        while matches!(self.peek(0), ' ' | '\r' | '\n' | '\u{85}' | '\u{2028}' | '\u{2029}') {
            if self.peek(0) != ' ' {
                if let Some(line_break) = self.scan_line_break() {
                    chunks.push(line_break);
                }
                end = self.get_mark();
            } else {
                self.forward(1);
                max_indent = max_indent.max(self.column);
            }
        }
        self.check_block_scalar_tab(start)?;
        Ok((chunks, max_indent, end))
    }

    fn scan_block_scalar_breaks(&mut self, indent: usize, start: Pos) -> Scan<(String, Pos)> {
        let mut chunks = String::new();
        let mut end = self.get_mark();
        while self.column < indent && self.peek(0) == ' ' {
            self.forward(1);
        }
        while is_break(self.peek(0)) {
            if let Some(line_break) = self.scan_line_break() {
                chunks.push(line_break);
            }
            end = self.get_mark();
            while self.column < indent && self.peek(0) == ' ' {
                self.forward(1);
            }
        }
        if self.column < indent {
            self.check_block_scalar_tab(start)?;
        }
        Ok((chunks, end))
    }

    fn scan_flow_scalar(&mut self, double: bool) -> Scan<Token> {
        let mut chunks = String::new();
        let start = self.get_mark();
        let quote = self.peek(0);
        self.forward(1);
        self.scan_flow_scalar_non_spaces(double, start, &mut chunks)?;
        while self.peek(0) != quote {
            self.scan_flow_scalar_spaces(start, &mut chunks)?;
            self.scan_flow_scalar_non_spaces(double, start, &mut chunks)?;
        }
        self.forward(1);
        let end = self.get_mark();
        Ok(Token {
            id: TokenId::Scalar,
            start,
            end,
            data: TokenData::Scalar {
                value: chunks,
                plain: false,
            },
        })
    }

    fn scan_flow_scalar_non_spaces(&mut self, double: bool, start: Pos, chunks: &mut String) -> Scan<()> {
        let context = Some("while scanning a double-quoted scalar");
        loop {
            let mut length = 0;
            while !(is_blank_or_break(self.peek(length)) || matches!(self.peek(length), '\'' | '"' | '\\')) {
                length += 1;
            }
            if length > 0 {
                chunks.push_str(&self.prefix(length));
                self.forward(length);
            }
            let ch = self.peek(0);
            if !double && ch == '\'' && self.peek(1) == '\'' {
                chunks.push('\'');
                self.forward(2);
            } else if (double && ch == '\'') || (!double && (ch == '"' || ch == '\\')) {
                chunks.push(ch);
                self.forward(1);
            } else if double && ch == '\\' {
                self.forward(1);
                let ch = self.peek(0);
                if let Some(replacement) = escape_replacement(ch) {
                    chunks.push(replacement);
                    self.forward(1);
                } else if let Some(length) = escape_code_length(ch) {
                    self.forward(1);
                    for k in 0..length {
                        if !self.peek(k).is_ascii_hexdigit() {
                            let problem = format!(
                                "expected escape sequence of {length} hexadecimal numbers, but found {}",
                                repr(self.peek(k))
                            );
                            return Err(self.error(context, Some(start), &problem));
                        }
                    }
                    let code = u32::from_str_radix(&self.prefix(length), 16).unwrap_or(u32::MAX);
                    match char::from_u32(code) {
                        Some(ch) => chunks.push(ch),
                        None => {
                            let problem = format!("found escape sequence of no character: {code:#x}");
                            return Err(self.error(context, Some(start), &problem));
                        }
                    }
                    self.forward(length);
                } else if is_break(ch) {
                    self.scan_line_break();
                    self.scan_flow_scalar_breaks(start, chunks)?;
                } else {
                    let problem = format!("found unknown escape character {}", repr(ch));
                    return Err(self.error(context, Some(start), &problem));
                }
            } else {
                return Ok(());
            }
        }
    }

    fn scan_flow_scalar_spaces(&mut self, start: Pos, chunks: &mut String) -> Scan<()> {
        let mut length = 0;
        while matches!(self.peek(length), ' ' | '\t') {
            length += 1;
        }
        let whitespaces = self.prefix(length);
        self.forward(length);
        let ch = self.peek(0);
        if ch == '\0' {
            return Err(self.error(
                Some("while scanning a quoted scalar"),
                Some(start),
                "found unexpected end of stream",
            ));
        } else if is_break(ch) {
            let line_break = self.scan_line_break();
            let mut breaks = String::new();
            self.scan_flow_scalar_breaks(start, &mut breaks)?;
            match line_break {
                Some('\n') if breaks.is_empty() => chunks.push(' '),
                Some('\n') | None => {}
                Some(other) => chunks.push(other),
            }
            chunks.push_str(&breaks);
        } else {
            chunks.push_str(&whitespaces);
        }
        Ok(())
    }

    fn scan_flow_scalar_breaks(&mut self, start: Pos, chunks: &mut String) -> Scan<()> {
        loop {
            if (self.prefix_is("---") || self.prefix_is("...")) && is_blank_or_break(self.peek(3)) {
                return Err(self.error(
                    Some("while scanning a quoted scalar"),
                    Some(start),
                    "found unexpected document separator",
                ));
            }
            while matches!(self.peek(0), ' ' | '\t') {
                self.forward(1);
            }
            if is_break(self.peek(0)) {
                if let Some(line_break) = self.scan_line_break() {
                    chunks.push(line_break);
                }
            } else {
                return Ok(());
            }
        }
    }

    fn scan_plain(&mut self) -> Scan<Token> {
        let mut chunks = String::new();
        let start = self.get_mark();
        let mut end = start;
        let indent = self.indent + 1;
        let mut spaces = String::new();
        loop {
            let mut length = 0;
            if self.peek(0) == '#' {
                break;
            }
            loop {
                let ch = self.peek(length);
                let next = self.peek(length + 1);
                if is_blank_or_break(ch)
                    || (ch == ':' && (is_blank_or_break(next) || (self.flow_level > 0 && ",[]{}".contains(next))))
                    || (self.flow_level > 0 && (",[]{}".contains(ch) || (ch == '?' && !self.libyaml)))
                {
                    break;
                }
                length += 1;
            }
            if length == 0 {
                break;
            }
            self.allow_simple_key = false;
            chunks.push_str(&spaces);
            chunks.push_str(&self.prefix(length));
            self.forward(length);
            end = self.get_mark();
            spaces = self.scan_plain_spaces(indent, start)?;
            if spaces.is_empty() || self.peek(0) == '#' || (self.flow_level == 0 && (self.column as i64) < indent) {
                break;
            }
        }
        Ok(Token {
            id: TokenId::Scalar,
            start,
            end,
            data: TokenData::Scalar {
                value: chunks,
                plain: true,
            },
        })
    }

    /// What separates two words of a plain scalar; empty when the scalar ends.
    fn scan_plain_spaces(&mut self, indent: i64, start: Pos) -> Scan<String> {
        let libyaml = self.libyaml;
        let is_blank = |ch: char| ch == ' ' || (libyaml && ch == '\t');
        let mut chunks = String::new();
        let mut length = 0;
        while is_blank(self.peek(length)) {
            length += 1;
        }
        let whitespaces = self.prefix(length);
        self.forward(length);
        let ch = self.peek(0);
        if is_break(ch) {
            let line_break = self.scan_line_break();
            self.allow_simple_key = true;
            let at_separator = |scanner: &Scanner| {
                (scanner.prefix_is("---") || scanner.prefix_is("...")) && is_blank_or_break(scanner.peek(3))
            };
            if at_separator(self) {
                return Ok(String::new());
            }
            let mut breaks = String::new();
            while is_blank(self.peek(0)) || is_break(self.peek(0)) {
                if is_blank(self.peek(0)) {
                    if self.peek(0) == '\t' && (self.column as i64) < indent {
                        let problem = "found a tab character that violates indentation";
                        return Err(self.error(Some("while scanning a plain scalar"), Some(start), problem));
                    }
                    self.forward(1);
                } else {
                    if let Some(line_break) = self.scan_line_break() {
                        breaks.push(line_break);
                    }
                    if at_separator(self) {
                        return Ok(String::new());
                    }
                }
            }
            match line_break {
                Some('\n') if breaks.is_empty() => chunks.push(' '),
                Some('\n') | None => {}
                Some(other) => chunks.push(other),
            }
            chunks.push_str(&breaks);
        } else if !whitespaces.is_empty() {
            chunks.push_str(&whitespaces);
        }
        Ok(chunks)
    }

    fn scan_tag_handle(&mut self, name: &str, start: Pos) -> Scan<String> {
        let context = format!("while scanning a {name}");
        let ch = self.peek(0);
        if ch != '!' {
            let problem = format!("expected '!', but found {}", repr(ch));
            return Err(self.error(Some(&context), Some(start), &problem));
        }
        let mut length = 1;
        let mut ch = self.peek(length);
        if ch != ' ' {
            while is_word_char(ch) {
                length += 1;
                ch = self.peek(length);
            }
            if ch != '!' {
                self.forward(length);
                let problem = format!("expected '!', but found {}", repr(ch));
                return Err(self.error(Some(&context), Some(start), &problem));
            }
            length += 1;
        }
        let value = self.prefix(length);
        self.forward(length);
        Ok(value)
    }

    fn scan_tag_uri(&mut self, name: &str, start: Pos) -> Scan<String> {
        let mut chunks = String::new();
        let mut length = 0;
        let mut ch = self.peek(length);
        while ch.is_ascii_alphanumeric() || "-;/?:@&=+$,_.!~*'()[]%".contains(ch) {
            if ch == '%' {
                chunks.push_str(&self.prefix(length));
                self.forward(length);
                length = 0;
                chunks.push_str(&self.scan_uri_escapes(name, start)?);
            } else {
                length += 1;
            }
            ch = self.peek(length);
        }
        if length > 0 {
            chunks.push_str(&self.prefix(length));
            self.forward(length);
        }
        if chunks.is_empty() {
            let problem = format!("expected URI, but found {}", repr(ch));
            return Err(self.error(Some(&format!("while parsing a {name}")), Some(start), &problem));
        }
        Ok(chunks)
    }

    fn scan_uri_escapes(&mut self, name: &str, start: Pos) -> Scan<String> {
        let context = format!("while scanning a {name}");
        let mut codes = Vec::new();
        let mark = self.get_mark();
        while self.peek(0) == '%' {
            self.forward(1);
            for k in 0..2 {
                if !self.peek(k).is_ascii_hexdigit() {
                    let problem = format!(
                        "expected URI escape sequence of 2 hexadecimal numbers, but found {}",
                        repr(self.peek(k))
                    );
                    return Err(self.error(Some(&context), Some(start), &problem));
                }
            }
            codes.push(u8::from_str_radix(&self.prefix(2), 16).unwrap_or(0));
            self.forward(2);
        }
        String::from_utf8(codes)
            .map_err(|error| YamlError::marked(&self.buffer, Some(&context), Some(start), &error.to_string(), mark))
    }

    /// Consume a line break: `\r\n`, `\r`, `\n` and NEL read as `\n`, the Unicode separators as themselves.
    fn scan_line_break(&mut self) -> Option<char> {
        let ch = self.peek(0);
        match ch {
            '\r' | '\n' | '\u{85}' => {
                if ch == '\r' && self.peek(1) == '\n' {
                    self.forward(2);
                } else {
                    self.forward(1);
                }
                Some('\n')
            }
            '\u{2028}' | '\u{2029}' => {
                self.forward(1);
                Some(ch)
            }
            _ => None,
        }
    }
}

fn escape_replacement(ch: char) -> Option<char> {
    Some(match ch {
        '0' => '\0',
        'a' => '\u{7}',
        'b' => '\u{8}',
        't' | '\t' => '\t',
        'n' => '\n',
        'v' => '\u{b}',
        'f' => '\u{c}',
        'r' => '\r',
        'e' => '\u{1b}',
        ' ' => ' ',
        '"' => '"',
        '\\' => '\\',
        '/' => '/',
        'N' => '\u{85}',
        '_' => '\u{a0}',
        'L' => '\u{2028}',
        'P' => '\u{2029}',
        _ => return None,
    })
}

fn escape_code_length(ch: char) -> Option<usize> {
    match ch {
        'x' => Some(2),
        'u' => Some(4),
        'U' => Some(8),
        _ => None,
    }
}

/// Reject a stream holding a character YAML does not allow, as PyYAML's reader does before scanning.
fn check_printable(text: &str) -> Scan<()> {
    let printable = |ch: char| {
        matches!(ch, '\t' | '\n' | '\r' | ' '..='~' | '\u{85}' | '\u{a0}'..='\u{d7ff}' | '\u{e000}'..='\u{fffd}')
            || ch >= '\u{10000}'
    };
    match text.chars().enumerate().find(|(_, ch)| !printable(*ch)) {
        Some((position, ch)) => Err(YamlError::new(format!(
            "unacceptable character #x{:04x}: special characters are not allowed\n  in \"<unicode string>\", \
             position {position}",
            ch as u32
        ))),
        None => Ok(()),
    }
}
