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

//! Events of a YAML stream: a port of PyYAML's parser.
//!
//! The parser decides where a node starts (at its anchor or tag when it has one, right after the `:` or `-`
//! when it is empty), which is the place a message about the node names. It follows `parser.py` state by state.

use std::collections::HashMap;

use super::scanner::{Pos, Scanner, Token, TokenData, TokenId};
use super::YamlError;
use crate::pyfmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum EventKind {
    StreamStart,
    StreamEnd,
    DocumentStart,
    DocumentEnd,
    Alias(String),
    Scalar {
        anchor: Option<String>,
        tag: Option<String>,
        /// True when the type is read from the text: a plain scalar without a tag, or one tagged `!`.
        plain_implicit: bool,
        value: String,
    },
    SequenceStart {
        anchor: Option<String>,
        tag: Option<String>,
    },
    SequenceEnd,
    MappingStart {
        anchor: Option<String>,
        tag: Option<String>,
    },
    MappingEnd,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Event {
    pub kind: EventKind,
    pub start: Pos,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    StreamStart,
    ImplicitDocumentStart,
    DocumentStart,
    DocumentEnd,
    DocumentContent,
    BlockNode,
    BlockSequenceFirstEntry,
    BlockSequenceEntry,
    IndentlessSequenceEntry,
    BlockMappingFirstKey,
    BlockMappingKey,
    BlockMappingValue,
    FlowSequenceFirstEntry,
    FlowSequenceEntry,
    FlowSequenceEntryMappingKey,
    FlowSequenceEntryMappingValue,
    FlowSequenceEntryMappingEnd,
    FlowMappingFirstKey,
    FlowMappingKey,
    FlowMappingValue,
    FlowMappingEmptyValue,
}

pub(crate) struct Parser {
    libyaml: bool,
    scanner: Scanner,
    current: Option<Event>,
    yaml_version: Option<(u64, u64)>,
    tag_handles: HashMap<String, String>,
    states: Vec<State>,
    marks: Vec<Pos>,
    state: Option<State>,
}

type Parse<T> = Result<T, YamlError>;

fn default_tag_handles() -> HashMap<String, String> {
    HashMap::from([
        ("!".to_string(), "!".to_string()),
        ("!!".to_string(), "tag:yaml.org,2002:".to_string()),
    ])
}

fn name_of(token: Token) -> String {
    match token.data {
        TokenData::Name(name) => name,
        _ => String::new(),
    }
}

impl Parser {
    /// Parser of `text`, as PyYAML's or, with `libyaml`, as the one of PyYAML's C loader.
    pub(crate) fn new(text: &str, libyaml: bool) -> Parse<Self> {
        Ok(Parser {
            libyaml,
            scanner: Scanner::new(text, libyaml)?,
            current: None,
            yaml_version: None,
            tag_handles: HashMap::new(),
            states: Vec::new(),
            marks: Vec::new(),
            state: Some(State::StreamStart),
        })
    }

    pub(crate) fn buffer(&self) -> &[char] {
        self.scanner.buffer()
    }

    /// The next event without taking it; None after the end of the stream.
    pub(crate) fn peek_event(&mut self) -> Parse<Option<&Event>> {
        if self.current.is_none() {
            if let Some(state) = self.state {
                self.current = Some(self.run(state)?);
            }
        }
        Ok(self.current.as_ref())
    }

    pub(crate) fn get_event(&mut self) -> Parse<Option<Event>> {
        self.peek_event()?;
        Ok(self.current.take())
    }

    fn error(&self, context: Option<&str>, context_mark: Option<Pos>, problem: &str, mark: Pos) -> YamlError {
        YamlError::marked(self.scanner.buffer(), context, context_mark, problem, mark)
    }

    fn check(&mut self, choices: &[TokenId]) -> Parse<bool> {
        self.scanner.check_token(choices)
    }

    /// The next token; the scanner always has one until the end of the stream is taken.
    fn peek(&mut self) -> Parse<Token> {
        match self.scanner.peek_token()? {
            Some(token) => Ok(token.clone()),
            None => Err(YamlError::new("unexpected end of the token stream")),
        }
    }

    fn get(&mut self) -> Parse<Token> {
        match self.scanner.get_token()? {
            Some(token) => Ok(token),
            None => Err(YamlError::new("unexpected end of the token stream")),
        }
    }

    fn pop_state(&mut self) {
        self.state = self.states.pop();
    }

    fn found(token: &Token) -> String {
        pyfmt::str_repr(token.id.name())
    }

    fn run(&mut self, state: State) -> Parse<Event> {
        match state {
            State::StreamStart => {
                let token = self.get()?;
                self.state = Some(State::ImplicitDocumentStart);
                Ok(Event {
                    kind: EventKind::StreamStart,
                    start: token.start,
                })
            }
            State::ImplicitDocumentStart => {
                if !self.check(&[TokenId::Directive, TokenId::DocumentStart, TokenId::StreamEnd])? {
                    self.tag_handles = default_tag_handles();
                    let token = self.peek()?;
                    self.states.push(State::DocumentEnd);
                    self.state = Some(State::BlockNode);
                    Ok(Event {
                        kind: EventKind::DocumentStart,
                        start: token.start,
                    })
                } else {
                    self.parse_document_start()
                }
            }
            State::DocumentStart => self.parse_document_start(),
            State::DocumentEnd => {
                let token = self.peek()?;
                if self.check(&[TokenId::DocumentEnd])? {
                    self.get()?;
                }
                self.state = Some(State::DocumentStart);
                Ok(Event {
                    kind: EventKind::DocumentEnd,
                    start: token.start,
                })
            }
            State::DocumentContent => {
                if self.check(&[
                    TokenId::Directive,
                    TokenId::DocumentStart,
                    TokenId::DocumentEnd,
                    TokenId::StreamEnd,
                ])? {
                    let mark = self.peek()?.start;
                    self.pop_state();
                    Ok(Self::empty_scalar(mark))
                } else {
                    self.parse_node(true, false)
                }
            }
            State::BlockNode => self.parse_node(true, false),
            State::BlockSequenceFirstEntry => {
                let token = self.get()?;
                self.marks.push(token.start);
                self.parse_block_sequence_entry()
            }
            State::BlockSequenceEntry => self.parse_block_sequence_entry(),
            State::IndentlessSequenceEntry => self.parse_indentless_sequence_entry(),
            State::BlockMappingFirstKey => {
                let token = self.get()?;
                self.marks.push(token.start);
                self.parse_block_mapping_key()
            }
            State::BlockMappingKey => self.parse_block_mapping_key(),
            State::BlockMappingValue => self.parse_block_mapping_value(),
            State::FlowSequenceFirstEntry => {
                let token = self.get()?;
                self.marks.push(token.start);
                self.parse_flow_sequence_entry(true)
            }
            State::FlowSequenceEntry => self.parse_flow_sequence_entry(false),
            State::FlowSequenceEntryMappingKey => {
                let token = self.get()?;
                if !self.check(&[TokenId::Value, TokenId::FlowEntry, TokenId::FlowSequenceEnd])? {
                    self.states.push(State::FlowSequenceEntryMappingValue);
                    self.parse_node(false, false)
                } else if self.libyaml {
                    // libyaml takes the token that follows the `?` here, and so fails on `[? ]` and `[? : a]`.
                    let next = self.get()?;
                    self.state = Some(State::FlowSequenceEntryMappingValue);
                    Ok(Self::empty_scalar(next.end))
                } else {
                    self.state = Some(State::FlowSequenceEntryMappingValue);
                    Ok(Self::empty_scalar(token.end))
                }
            }
            State::FlowSequenceEntryMappingValue => {
                if self.check(&[TokenId::Value])? {
                    let token = self.get()?;
                    if !self.check(&[TokenId::FlowEntry, TokenId::FlowSequenceEnd])? {
                        self.states.push(State::FlowSequenceEntryMappingEnd);
                        self.parse_node(false, false)
                    } else {
                        self.state = Some(State::FlowSequenceEntryMappingEnd);
                        Ok(Self::empty_scalar(self.empty_flow_mark(&token)?))
                    }
                } else {
                    self.state = Some(State::FlowSequenceEntryMappingEnd);
                    let token = self.peek()?;
                    Ok(Self::empty_scalar(token.start))
                }
            }
            State::FlowSequenceEntryMappingEnd => {
                self.state = Some(State::FlowSequenceEntry);
                let token = self.peek()?;
                Ok(Event {
                    kind: EventKind::MappingEnd,
                    start: token.start,
                })
            }
            State::FlowMappingFirstKey => {
                let token = self.get()?;
                self.marks.push(token.start);
                self.parse_flow_mapping_key(true)
            }
            State::FlowMappingKey => self.parse_flow_mapping_key(false),
            State::FlowMappingValue => {
                if self.check(&[TokenId::Value])? {
                    let token = self.get()?;
                    if !self.check(&[TokenId::FlowEntry, TokenId::FlowMappingEnd])? {
                        self.states.push(State::FlowMappingKey);
                        self.parse_node(false, false)
                    } else {
                        self.state = Some(State::FlowMappingKey);
                        Ok(Self::empty_scalar(self.empty_flow_mark(&token)?))
                    }
                } else {
                    self.state = Some(State::FlowMappingKey);
                    let token = self.peek()?;
                    Ok(Self::empty_scalar(token.start))
                }
            }
            State::FlowMappingEmptyValue => {
                self.state = Some(State::FlowMappingKey);
                let token = self.peek()?;
                Ok(Self::empty_scalar(token.start))
            }
        }
    }

    /// Place of a key or a value left empty in brackets: PyYAML puts it right after the `?` or `:` taken,
    /// libyaml at the token that follows.
    fn empty_flow_mark(&mut self, indicator: &Token) -> Parse<Pos> {
        if self.libyaml {
            Ok(self.peek()?.start)
        } else {
            Ok(indicator.end)
        }
    }

    /// The scalar a node without content is: empty and plain, so it reads as null.
    fn empty_scalar(mark: Pos) -> Event {
        Event {
            kind: EventKind::Scalar {
                anchor: None,
                tag: None,
                plain_implicit: true,
                value: String::new(),
            },
            start: mark,
        }
    }

    fn parse_document_start(&mut self) -> Parse<Event> {
        while self.check(&[TokenId::DocumentEnd])? {
            self.get()?;
        }
        if !self.check(&[TokenId::StreamEnd])? {
            let start = self.peek()?.start;
            self.process_directives()?;
            if !self.check(&[TokenId::DocumentStart])? {
                let token = self.peek()?;
                let problem = format!("expected '<document start>', but found {}", Self::found(&token));
                return Err(self.error(None, None, &problem, token.start));
            }
            self.get()?;
            self.states.push(State::DocumentEnd);
            self.state = Some(State::DocumentContent);
            Ok(Event {
                kind: EventKind::DocumentStart,
                start,
            })
        } else {
            let token = self.get()?;
            self.state = None;
            Ok(Event {
                kind: EventKind::StreamEnd,
                start: token.start,
            })
        }
    }

    fn process_directives(&mut self) -> Parse<()> {
        self.yaml_version = None;
        self.tag_handles = HashMap::new();
        while self.check(&[TokenId::Directive])? {
            let token = self.get()?;
            match token.data {
                TokenData::YamlDirective(major, minor) => {
                    if self.yaml_version.is_some() {
                        return Err(self.error(None, None, "found duplicate YAML directive", token.start));
                    }
                    if major != 1 {
                        let problem = "found incompatible YAML document (version 1.* is required)";
                        return Err(self.error(None, None, problem, token.start));
                    }
                    self.yaml_version = Some((major, minor));
                }
                TokenData::TagDirective(handle, prefix) => {
                    if self.tag_handles.contains_key(&handle) {
                        let problem = format!("duplicate tag handle {}", pyfmt::str_repr(&handle));
                        return Err(self.error(None, None, &problem, token.start));
                    }
                    self.tag_handles.insert(handle, prefix);
                }
                _ => {}
            }
        }
        for (handle, prefix) in default_tag_handles() {
            self.tag_handles.entry(handle).or_insert(prefix);
        }
        Ok(())
    }

    fn parse_node(&mut self, block: bool, indentless_sequence: bool) -> Parse<Event> {
        if self.check(&[TokenId::Alias])? {
            let token = self.get()?;
            self.pop_state();
            let start = token.start;
            return Ok(Event {
                kind: EventKind::Alias(name_of(token)),
                start,
            });
        }
        let mut anchor = None;
        let mut tag_token: Option<(Option<String>, String)> = None;
        let mut start_mark = None;
        let mut tag_mark = None;
        let take_tag = |token: Token| match token.data {
            TokenData::Tag(handle, suffix) => Some((handle, suffix)),
            _ => None,
        };
        if self.check(&[TokenId::Anchor])? {
            let token = self.get()?;
            start_mark = Some(token.start);
            anchor = Some(name_of(token));
            if self.check(&[TokenId::Tag])? {
                let token = self.get()?;
                tag_mark = Some(token.start);
                tag_token = take_tag(token);
            }
        } else if self.check(&[TokenId::Tag])? {
            let token = self.get()?;
            start_mark = Some(token.start);
            tag_mark = Some(token.start);
            tag_token = take_tag(token);
            if self.check(&[TokenId::Anchor])? {
                let token = self.get()?;
                anchor = Some(name_of(token));
            }
        }
        let tag = match tag_token {
            Some((Some(handle), suffix)) => match self.tag_handles.get(&handle) {
                Some(prefix) => Some(format!("{prefix}{suffix}")),
                None => {
                    let problem = format!("found undefined tag handle {}", pyfmt::str_repr(&handle));
                    let mark = tag_mark.unwrap_or_default();
                    return Err(self.error(Some("while parsing a node"), start_mark, &problem, mark));
                }
            },
            Some((None, suffix)) => Some(suffix),
            None => None,
        };
        let start = match start_mark {
            Some(mark) => mark,
            None => self.peek()?.start,
        };
        if indentless_sequence && self.check(&[TokenId::BlockEntry])? {
            self.state = Some(State::IndentlessSequenceEntry);
            return Ok(Event {
                kind: EventKind::SequenceStart { anchor, tag },
                start,
            });
        }
        if self.check(&[TokenId::Scalar])? {
            let token = self.get()?;
            let TokenData::Scalar { value, plain } = token.data else {
                return Err(YamlError::new("scalar token without a value"));
            };
            let plain_implicit = (plain && tag.is_none()) || tag.as_deref() == Some("!");
            self.pop_state();
            Ok(Event {
                kind: EventKind::Scalar {
                    anchor,
                    tag,
                    plain_implicit,
                    value,
                },
                start,
            })
        } else if self.check(&[TokenId::FlowSequenceStart])? {
            self.state = Some(State::FlowSequenceFirstEntry);
            Ok(Event {
                kind: EventKind::SequenceStart { anchor, tag },
                start,
            })
        } else if self.check(&[TokenId::FlowMappingStart])? {
            self.state = Some(State::FlowMappingFirstKey);
            Ok(Event {
                kind: EventKind::MappingStart { anchor, tag },
                start,
            })
        } else if block && self.check(&[TokenId::BlockSequenceStart])? {
            self.state = Some(State::BlockSequenceFirstEntry);
            Ok(Event {
                kind: EventKind::SequenceStart { anchor, tag },
                start,
            })
        } else if block && self.check(&[TokenId::BlockMappingStart])? {
            self.state = Some(State::BlockMappingFirstKey);
            Ok(Event {
                kind: EventKind::MappingStart { anchor, tag },
                start,
            })
        } else if anchor.is_some() || tag.is_some() {
            // A node of properties alone is an empty scalar; its type is read from the text unless it has a tag.
            // PyYAML reads a lone `!` as no tag, so the node is null; libyaml as a tag, so it is an empty string.
            let plain_implicit = tag.is_none() || (tag.as_deref() == Some("!") && !self.libyaml);
            self.pop_state();
            Ok(Event {
                kind: EventKind::Scalar {
                    anchor,
                    tag,
                    plain_implicit,
                    value: String::new(),
                },
                start,
            })
        } else {
            let node = if block { "block" } else { "flow" };
            let token = self.peek()?;
            let problem = format!("expected the node content, but found {}", Self::found(&token));
            Err(self.error(
                Some(&format!("while parsing a {node} node")),
                Some(start),
                &problem,
                token.start,
            ))
        }
    }

    fn parse_block_sequence_entry(&mut self) -> Parse<Event> {
        if self.check(&[TokenId::BlockEntry])? {
            let token = self.get()?;
            if !self.check(&[TokenId::BlockEntry, TokenId::BlockEnd])? {
                self.states.push(State::BlockSequenceEntry);
                return self.parse_node(true, false);
            }
            self.state = Some(State::BlockSequenceEntry);
            return Ok(Self::empty_scalar(token.end));
        }
        if !self.check(&[TokenId::BlockEnd])? {
            let token = self.peek()?;
            let problem = format!("expected <block end>, but found {}", Self::found(&token));
            let context_mark = self.marks.last().copied();
            return Err(self.error(
                Some("while parsing a block collection"),
                context_mark,
                &problem,
                token.start,
            ));
        }
        let token = self.get()?;
        self.pop_state();
        self.marks.pop();
        Ok(Event {
            kind: EventKind::SequenceEnd,
            start: token.start,
        })
    }

    fn parse_indentless_sequence_entry(&mut self) -> Parse<Event> {
        if self.check(&[TokenId::BlockEntry])? {
            let token = self.get()?;
            if !self.check(&[TokenId::BlockEntry, TokenId::Key, TokenId::Value, TokenId::BlockEnd])? {
                self.states.push(State::IndentlessSequenceEntry);
                return self.parse_node(true, false);
            }
            self.state = Some(State::IndentlessSequenceEntry);
            return Ok(Self::empty_scalar(token.end));
        }
        let token = self.peek()?;
        self.pop_state();
        Ok(Event {
            kind: EventKind::SequenceEnd,
            start: token.start,
        })
    }

    fn parse_block_mapping_key(&mut self) -> Parse<Event> {
        if self.check(&[TokenId::Key])? {
            let token = self.get()?;
            if !self.check(&[TokenId::Key, TokenId::Value, TokenId::BlockEnd])? {
                self.states.push(State::BlockMappingValue);
                return self.parse_node(true, true);
            }
            self.state = Some(State::BlockMappingValue);
            return Ok(Self::empty_scalar(token.end));
        }
        if !self.check(&[TokenId::BlockEnd])? {
            let token = self.peek()?;
            let problem = format!("expected <block end>, but found {}", Self::found(&token));
            let context_mark = self.marks.last().copied();
            return Err(self.error(
                Some("while parsing a block mapping"),
                context_mark,
                &problem,
                token.start,
            ));
        }
        let token = self.get()?;
        self.pop_state();
        self.marks.pop();
        Ok(Event {
            kind: EventKind::MappingEnd,
            start: token.start,
        })
    }

    fn parse_block_mapping_value(&mut self) -> Parse<Event> {
        if self.check(&[TokenId::Value])? {
            let token = self.get()?;
            if !self.check(&[TokenId::Key, TokenId::Value, TokenId::BlockEnd])? {
                self.states.push(State::BlockMappingKey);
                return self.parse_node(true, true);
            }
            self.state = Some(State::BlockMappingKey);
            return Ok(Self::empty_scalar(token.end));
        }
        self.state = Some(State::BlockMappingKey);
        let token = self.peek()?;
        Ok(Self::empty_scalar(token.start))
    }

    fn parse_flow_sequence_entry(&mut self, first: bool) -> Parse<Event> {
        if !self.check(&[TokenId::FlowSequenceEnd])? {
            if !first {
                if self.check(&[TokenId::FlowEntry])? {
                    self.get()?;
                } else {
                    let token = self.peek()?;
                    let problem = format!("expected ',' or ']', but got {}", Self::found(&token));
                    let context_mark = self.marks.last().copied();
                    return Err(self.error(
                        Some("while parsing a flow sequence"),
                        context_mark,
                        &problem,
                        token.start,
                    ));
                }
            }
            if self.check(&[TokenId::Key])? {
                // `[a: b]`: a mapping of one pair written as an entry.
                let token = self.peek()?;
                self.state = Some(State::FlowSequenceEntryMappingKey);
                return Ok(Event {
                    kind: EventKind::MappingStart {
                        anchor: None,
                        tag: None,
                    },
                    start: token.start,
                });
            } else if !self.check(&[TokenId::FlowSequenceEnd])? {
                self.states.push(State::FlowSequenceEntry);
                return self.parse_node(false, false);
            }
        }
        let token = self.get()?;
        self.pop_state();
        self.marks.pop();
        Ok(Event {
            kind: EventKind::SequenceEnd,
            start: token.start,
        })
    }

    fn parse_flow_mapping_key(&mut self, first: bool) -> Parse<Event> {
        if !self.check(&[TokenId::FlowMappingEnd])? {
            if !first {
                if self.check(&[TokenId::FlowEntry])? {
                    self.get()?;
                } else {
                    let token = self.peek()?;
                    let problem = format!("expected ',' or '}}', but got {}", Self::found(&token));
                    let context_mark = self.marks.last().copied();
                    return Err(self.error(
                        Some("while parsing a flow mapping"),
                        context_mark,
                        &problem,
                        token.start,
                    ));
                }
            }
            if self.check(&[TokenId::Key])? {
                let token = self.get()?;
                if !self.check(&[TokenId::Value, TokenId::FlowEntry, TokenId::FlowMappingEnd])? {
                    self.states.push(State::FlowMappingValue);
                    return self.parse_node(false, false);
                }
                self.state = Some(State::FlowMappingValue);
                return Ok(Self::empty_scalar(self.empty_flow_mark(&token)?));
            } else if !self.check(&[TokenId::FlowMappingEnd])? {
                self.states.push(State::FlowMappingEmptyValue);
                return self.parse_node(false, false);
            }
        }
        let token = self.get()?;
        self.pop_state();
        self.marks.pop();
        Ok(Event {
            kind: EventKind::MappingEnd,
            start: token.start,
        })
    }
}
