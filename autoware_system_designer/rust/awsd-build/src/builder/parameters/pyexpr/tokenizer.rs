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

//! Tokens of Python source text, read one at a time as the parser asks for them.
//!
//! The reader follows the tokenizer of CPython 3.12 state by state, because the message of a syntax error depends
//! on how far the text was read when the error showed: lines are loaded one by one, a token carries the line it
//! ends the reading on, and the text of an f-string is read in a mode of its own.

use super::unicode;
use std::cmp::Ordering;

const EOF: i32 = -1;
const MAXINDENT: usize = 100;
const MAXLEVEL: usize = 200;
const MAXFSTRINGLEVEL: usize = 150;
const MAX_EXPR_NESTING: i32 = 3;
const TABSIZE: usize = 8;
const ALTTABSIZE: usize = 1;

/// State of the reader once it stopped, as the error report asks for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Done {
    Ok,
    Eof,
    /// A syntax error was recorded in `Tokenizer::error`.
    Error,
    LineCont,
    Dedent,
    TooDeep,
    TabSpace,
}

/// Kind of a token, named as the token types of CPython.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TokenKind {
    EndMarker,
    Name,
    Number,
    String,
    Newline,
    Indent,
    Dedent,
    /// An operator or delimiter; one unknown character is an operator no rule takes.
    Op,
    FStringStart,
    FStringMiddle,
    FStringEnd,
    Async,
    Await,
    ErrorToken,
    /// A reserved word; the parser turns a name token into it.
    Keyword,
}

/// A token and where its text lies.
#[derive(Clone, Debug)]
pub(super) struct Token {
    pub kind: TokenKind,
    pub text: String,
    pub lineno: u32,
    pub col_offset: i64,
    pub end_col_offset: i64,
    /// Depth of open brackets after the token.
    pub level: usize,
}

/// A syntax error the reader found: message and line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TokenError {
    pub message: String,
    pub lineno: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ModeKind {
    Regular,
    FString,
}

/// Reading mode: the regular one at the bottom, one more for each f-string being read.
#[derive(Clone, Debug)]
struct Mode {
    kind: ModeKind,
    curly_bracket_depth: i32,
    curly_bracket_expr_start_depth: i32,
    quote: u8,
    quote_size: usize,
    raw: bool,
    start: usize,
    multi_line_start: usize,
    line_start: u32,
    /// The expression of the current replacement field ended: what follows is its format specification.
    last_expr_ended: bool,
}

impl Mode {
    fn regular() -> Self {
        Mode {
            kind: ModeKind::Regular,
            curly_bracket_depth: 0,
            curly_bracket_expr_start_depth: -1,
            quote: 0,
            quote_size: 0,
            raw: false,
            start: 0,
            multi_line_start: 0,
            line_start: 0,
            last_expr_ended: false,
        }
    }

    fn inside_fstring_expr(&self) -> bool {
        self.curly_bracket_expr_start_depth >= 0
    }
}

/// Splitter of a source text into tokens, one per call.
pub(super) struct Tokenizer {
    buf: Vec<u8>,
    cur: usize,
    inp: usize,
    line_start: usize,
    multi_line_start: usize,
    start: Option<usize>,
    pub lineno: u32,
    first_lineno: u32,
    col_offset: i64,
    starting_col_offset: i64,
    pub done: Done,
    pub error: Option<TokenError>,
    /// Open brackets with the line each was opened on.
    parens: Vec<(u8, u32)>,
    atbol: bool,
    indstack: Vec<usize>,
    altindstack: Vec<usize>,
    pendin: i32,
    modes: Vec<Mode>,
}

fn is_digit(c: i32) -> bool {
    (b'0' as i32..=b'9' as i32).contains(&c)
}

fn is_xdigit(c: i32) -> bool {
    is_digit(c) || (b'a' as i32..=b'f' as i32).contains(&c) || (b'A' as i32..=b'F' as i32).contains(&c)
}

fn is_potential_identifier_start(c: i32) -> bool {
    (b'a' as i32..=b'z' as i32).contains(&c) || (b'A' as i32..=b'Z' as i32).contains(&c) || c == b'_' as i32 || c >= 128
}

fn is_potential_identifier_char(c: i32) -> bool {
    is_potential_identifier_start(c) || is_digit(c)
}

fn is(c: i32, byte: u8) -> bool {
    c == byte as i32
}

fn is_two_char_operator(a: u8, b: u8) -> bool {
    matches!(
        (a, b),
        (b'!', b'=')
            | (b'%', b'=')
            | (b'&', b'=')
            | (b'*', b'*')
            | (b'*', b'=')
            | (b'+', b'=')
            | (b'-', b'=')
            | (b'-', b'>')
            | (b'/', b'/')
            | (b'/', b'=')
            | (b':', b'=')
            | (b'<', b'<')
            | (b'<', b'=')
            | (b'<', b'>')
            | (b'=', b'=')
            | (b'>', b'=')
            | (b'>', b'>')
            | (b'@', b'=')
            | (b'^', b'=')
            | (b'|', b'=')
    )
}

fn is_three_char_operator(a: u8, b: u8, c: u8) -> bool {
    matches!(
        (a, b, c),
        (b'*', b'*', b'=') | (b'.', b'.', b'.') | (b'/', b'/', b'=') | (b'<', b'<', b'=') | (b'>', b'>', b'=')
    )
}

impl Tokenizer {
    /// Reader of *source*, whose line ends are written as CR, LF or both.
    pub fn new(source: &str) -> Self {
        let mut buf = Vec::with_capacity(source.len());
        let bytes = source.as_bytes();
        let mut index = 0;
        while index < bytes.len() {
            let byte = bytes[index];
            if byte == b'\r' {
                buf.push(b'\n');
                if bytes.get(index + 1) == Some(&b'\n') {
                    index += 1;
                }
            } else {
                buf.push(byte);
            }
            index += 1;
        }
        Tokenizer {
            buf,
            cur: 0,
            inp: 0,
            line_start: 0,
            multi_line_start: 0,
            start: None,
            lineno: 0,
            first_lineno: 0,
            col_offset: -1,
            starting_col_offset: -1,
            done: Done::Ok,
            error: None,
            parens: Vec::new(),
            atbol: true,
            indstack: vec![0],
            altindstack: vec![0],
            pendin: 0,
            modes: vec![Mode::regular()],
        }
    }

    /// Depth of open brackets.
    pub fn level(&self) -> usize {
        self.parens.len()
    }

    /// The innermost open bracket and the line it was opened on.
    pub fn innermost_open(&self) -> Option<(char, u32)> {
        self.parens.last().map(|(c, line)| (*c as char, *line))
    }

    /// Whether the text of an f-string is being read.
    pub fn inside_fstring(&self) -> bool {
        self.modes.len() > 1
    }

    fn nextc(&mut self) -> i32 {
        loop {
            if self.cur != self.inp {
                self.col_offset += 1;
                let c = self.buf[self.cur];
                self.cur += 1;
                return c as i32;
            }
            if self.done != Done::Ok {
                return EOF;
            }
            if self.inp >= self.buf.len() {
                self.done = Done::Eof;
                return EOF;
            }
            let end = match self.buf[self.inp..].iter().position(|b| *b == b'\n') {
                Some(offset) => self.inp + offset + 1,
                None => self.buf.len(),
            };
            self.line_start = self.cur;
            self.lineno += 1;
            self.col_offset = 0;
            self.inp = end;
        }
    }

    fn backup(&mut self, c: i32) {
        if c != EOF && self.cur > 0 {
            self.cur -= 1;
            self.col_offset -= 1;
        }
    }

    fn syntaxerror(&mut self, message: impl Into<String>) -> TokenKind {
        if self.done != Done::Error {
            self.error = Some(TokenError {
                message: message.into(),
                lineno: self.lineno,
            });
            self.done = Done::Error;
        }
        TokenKind::ErrorToken
    }

    fn indenterror(&mut self) -> TokenKind {
        self.done = Done::TabSpace;
        self.cur = self.inp;
        TokenKind::ErrorToken
    }

    fn make(&self, kind: TokenKind, span: Option<(usize, usize)>) -> Token {
        let string_literal = matches!(kind, TokenKind::String | TokenKind::FStringMiddle);
        let (text, col_offset, end_col_offset) = match span {
            Some((start, end)) if start <= end && end <= self.buf.len() => (
                String::from_utf8_lossy(&self.buf[start..end]).into_owned(),
                self.starting_col_offset,
                self.col_offset,
            ),
            _ => (String::new(), -1, -1),
        };
        Token {
            kind,
            text,
            lineno: if string_literal { self.first_lineno } else { self.lineno },
            col_offset,
            end_col_offset,
            level: self.parens.len(),
        }
    }

    fn span(&self) -> Option<(usize, usize)> {
        self.start.map(|start| (start, self.cur))
    }

    /// Whether the characters of *test* follow, ending a word; nothing is read either way.
    fn lookahead(&mut self, test: &[u8]) -> bool {
        let mut matched = 0;
        loop {
            let c = self.nextc();
            if matched < test.len() && c == test[matched] as i32 {
                matched += 1;
                continue;
            }
            let res = matched == test.len() && !is_potential_identifier_char(c);
            self.backup(c);
            for _ in 0..matched {
                self.cur -= 1;
                self.col_offset -= 1;
            }
            return res;
        }
    }

    /// False, with the error recorded, when the character after a number makes it no number.
    fn verify_end_of_number(&mut self, c: i32, kind: &str) -> bool {
        let keyword_follows = if is(c, b'a') {
            self.lookahead(b"nd")
        } else if is(c, b'e') {
            self.lookahead(b"lse")
        } else if is(c, b'f') {
            self.lookahead(b"or")
        } else if is(c, b'i') {
            let c2 = self.nextc();
            self.backup(c2);
            is(c2, b'f') || is(c2, b'n') || is(c2, b's')
        } else if is(c, b'o') {
            self.lookahead(b"r")
        } else if is(c, b'n') {
            self.lookahead(b"ot")
        } else {
            false
        };
        if !keyword_follows && c < 128 && is_potential_identifier_char(c) {
            self.backup(c);
            self.syntaxerror(format!("invalid {kind} literal"));
            return false;
        }
        true
    }

    /// False, with the error recorded, when the word just read is no identifier.
    fn verify_identifier(&mut self) -> bool {
        let start = self.start.unwrap_or(self.cur);
        let text = String::from_utf8_lossy(&self.buf[start..self.cur]).into_owned();
        let mut offset = 0;
        for (index, ch) in text.chars().enumerate() {
            let valid = if index == 0 {
                unicode::is_xid_start(ch)
            } else {
                unicode::is_xid_continue(ch)
            };
            if !valid {
                self.cur = start + offset + ch.len_utf8();
                if unicode::is_printable(ch) {
                    self.syntaxerror(format!("invalid character '{ch}' (U+{:04X})", ch as u32));
                } else {
                    self.syntaxerror(format!("invalid non-printable character U+{:04X}", ch as u32));
                }
                return false;
            }
            offset += ch.len_utf8();
        }
        true
    }

    /// The character after the digits of a decimal number, or 0 with the error recorded.
    fn decimal_tail(&mut self) -> i32 {
        loop {
            let mut c;
            loop {
                c = self.nextc();
                if !is_digit(c) {
                    break;
                }
            }
            if !is(c, b'_') {
                return c;
            }
            c = self.nextc();
            if !is_digit(c) {
                self.backup(c);
                self.syntaxerror("invalid decimal literal");
                return 0;
            }
        }
    }

    /// The character after a backslash and the line end it joins, or -1 with the state set.
    fn continuation_line(&mut self) -> i32 {
        let c = self.nextc();
        if !is(c, b'\n') {
            self.done = Done::LineCont;
            return -1;
        }
        let c = self.nextc();
        if c == EOF {
            self.done = Done::Eof;
            self.cur = self.inp;
            return -1;
        }
        self.backup(c);
        c
    }

    /// The next token. After an error token `done` and `error` say what happened.
    pub fn get(&mut self) -> Token {
        let top = self.modes.len() - 1;
        if self.modes[top].kind == ModeKind::Regular {
            self.get_normal_mode(top)
        } else {
            self.get_fstring_mode(top)
        }
    }

    fn error_token(&self) -> Token {
        self.make(TokenKind::ErrorToken, None)
    }

    fn get_normal_mode(&mut self, mode: usize) -> Token {
        let mut c;
        let mut blankline;
        'nextline: loop {
            self.start = None;
            self.starting_col_offset = -1;
            blankline = false;

            if self.atbol {
                let mut col = 0usize;
                let mut altcol = 0usize;
                self.atbol = false;
                let mut cont_line_col = 0usize;
                loop {
                    c = self.nextc();
                    if is(c, b' ') {
                        col += 1;
                        altcol += 1;
                    } else if is(c, b'\t') {
                        col = (col / TABSIZE + 1) * TABSIZE;
                        altcol = (altcol / ALTTABSIZE + 1) * ALTTABSIZE;
                    } else if c == 0x0c {
                        col = 0;
                        altcol = 0;
                    } else if is(c, b'\\') {
                        if cont_line_col == 0 {
                            cont_line_col = col;
                        }
                        c = self.continuation_line();
                        if c == -1 {
                            return self.error_token();
                        }
                    } else {
                        break;
                    }
                }
                self.backup(c);
                if is(c, b'#') || is(c, b'\n') || is(c, b'\r') {
                    blankline = true;
                }
                if !blankline && self.parens.is_empty() {
                    if cont_line_col != 0 {
                        col = cont_line_col;
                        altcol = cont_line_col;
                    }
                    let top = self.indstack.len() - 1;
                    match col.cmp(&self.indstack[top]) {
                        Ordering::Equal => {
                            if altcol != self.altindstack[top] {
                                let kind = self.indenterror();
                                return self.make(kind, None);
                            }
                        }
                        Ordering::Greater => {
                            if self.indstack.len() >= MAXINDENT {
                                self.done = Done::TooDeep;
                                self.cur = self.inp;
                                return self.error_token();
                            }
                            if altcol <= self.altindstack[top] {
                                let kind = self.indenterror();
                                return self.make(kind, None);
                            }
                            self.pendin += 1;
                            self.indstack.push(col);
                            self.altindstack.push(altcol);
                        }
                        Ordering::Less => {
                            while self.indstack.len() > 1 && col < self.indstack[self.indstack.len() - 1] {
                                self.pendin -= 1;
                                self.indstack.pop();
                                self.altindstack.pop();
                            }
                            let top = self.indstack.len() - 1;
                            if col != self.indstack[top] {
                                self.done = Done::Dedent;
                                self.cur = self.inp;
                                return self.error_token();
                            }
                            if altcol != self.altindstack[top] {
                                let kind = self.indenterror();
                                return self.make(kind, None);
                            }
                        }
                    }
                }
            }

            self.start = Some(self.cur);
            self.starting_col_offset = self.col_offset;

            if self.pendin != 0 {
                if self.pendin < 0 {
                    self.pendin += 1;
                    return self.make(TokenKind::Dedent, None);
                }
                self.pendin -= 1;
                return self.make(TokenKind::Indent, None);
            }

            'again: loop {
                self.start = None;
                loop {
                    c = self.nextc();
                    if !(is(c, b' ') || is(c, b'\t') || c == 0x0c) {
                        break;
                    }
                }
                self.start = Some(self.cur.saturating_sub(1));
                self.starting_col_offset = self.col_offset - 1;

                if is(c, b'#') {
                    while c != EOF && !is(c, b'\n') && !is(c, b'\r') {
                        c = self.nextc();
                    }
                }

                if c == EOF {
                    if !self.parens.is_empty() {
                        return self.error_token();
                    }
                    let kind = if self.done == Done::Eof {
                        TokenKind::EndMarker
                    } else {
                        TokenKind::ErrorToken
                    };
                    return self.make(kind, None);
                }

                if is_potential_identifier_start(c) {
                    return self.identifier_or_prefixed_string(c, mode);
                }

                if is(c, b'\n') {
                    self.atbol = true;
                    if blankline || !self.parens.is_empty() {
                        continue 'nextline;
                    }
                    let start = self.start.unwrap_or(self.cur);
                    let end = self.cur.saturating_sub(1).max(start);
                    return self.make(TokenKind::Newline, Some((start, end)));
                }

                if is(c, b'.') {
                    c = self.nextc();
                    if is_digit(c) {
                        return self.number_from(NumberEntry::Fraction, c);
                    } else if is(c, b'.') {
                        c = self.nextc();
                        if is(c, b'.') {
                            return self.make(TokenKind::Op, self.span());
                        }
                        self.backup(c);
                        self.backup(b'.' as i32);
                    } else {
                        self.backup(c);
                    }
                    return self.make(TokenKind::Op, self.span());
                }

                if is_digit(c) {
                    return self.number_from(NumberEntry::Start, c);
                }

                if is(c, b'\'') || is(c, b'"') {
                    return self.string(c);
                }

                if is(c, b'\\') {
                    if self.continuation_line() == -1 {
                        return self.error_token();
                    }
                    continue 'again;
                }
                break;
            }
            break;
        }

        // A punctuation character.
        let byte = c as u8;
        let is_punctuation = matches!(byte, b':' | b'}' | b'!' | b'{');
        if is_punctuation && self.inside_fstring() && self.modes[mode].inside_fstring_expr() {
            let cursor = self.modes[mode].curly_bracket_depth - i32::from(byte != b'{');
            if cursor == 0 {
                let top = self.modes.len() - 1;
                self.modes[top].last_expr_ended = byte != b'{';
            }
            if byte == b':' && cursor == self.modes[mode].curly_bracket_expr_start_depth {
                self.modes[mode].kind = ModeKind::FString;
                return self.make(TokenKind::Op, self.span());
            }
        }

        // An operator of two or three characters.
        let c2 = self.nextc();
        if c2 != EOF && is_two_char_operator(byte, c2 as u8) {
            let c3 = self.nextc();
            if !(c3 != EOF && is_three_char_operator(byte, c2 as u8, c3 as u8)) {
                self.backup(c3);
            }
            return self.make(TokenKind::Op, self.span());
        }
        self.backup(c2);

        match byte {
            b'(' | b'[' | b'{' => {
                if self.parens.len() >= MAXLEVEL {
                    let kind = self.syntaxerror("too many nested parentheses");
                    return self.make(kind, None);
                }
                self.parens.push((byte, self.lineno));
                if self.inside_fstring() {
                    self.modes[mode].curly_bracket_depth += 1;
                }
            }
            b')' | b']' | b'}' => {
                if self.inside_fstring() && self.modes[mode].curly_bracket_depth == 0 && byte == b'}' {
                    let kind = self.syntaxerror("f-string: single '}' is not allowed");
                    return self.make(kind, None);
                }
                let Some((opening, opening_line)) = self.parens.pop() else {
                    let kind = self.syntaxerror(format!("unmatched '{}'", byte as char));
                    return self.make(kind, None);
                };
                let matching = matches!((opening, byte), (b'(', b')') | (b'[', b']') | (b'{', b'}'));
                if !matching {
                    if self.inside_fstring() && opening == b'{' {
                        let previous_bracket = self.modes[mode].curly_bracket_depth - 1;
                        if previous_bracket == self.modes[mode].curly_bracket_expr_start_depth {
                            let kind = self.syntaxerror(format!("f-string: unmatched '{}'", byte as char));
                            return self.make(kind, None);
                        }
                    }
                    let kind = if opening_line != self.lineno {
                        self.syntaxerror(format!(
                            "closing parenthesis '{}' does not match opening parenthesis '{}' on line {}",
                            byte as char, opening as char, opening_line
                        ))
                    } else {
                        self.syntaxerror(format!(
                            "closing parenthesis '{}' does not match opening parenthesis '{}'",
                            byte as char, opening as char
                        ))
                    };
                    return self.make(kind, None);
                }
                if self.inside_fstring() {
                    let current = &mut self.modes[mode];
                    current.curly_bracket_depth -= 1;
                    if byte == b'}' && current.curly_bracket_depth == current.curly_bracket_expr_start_depth {
                        current.curly_bracket_expr_start_depth -= 1;
                        current.kind = ModeKind::FString;
                    }
                }
            }
            _ => {}
        }

        if !(0x20..0x7f).contains(&byte) {
            let kind = self.syntaxerror(format!("invalid non-printable character U+{:04X}", byte));
            return self.make(kind, None);
        }

        self.make(TokenKind::Op, self.span())
    }

    /// A name, or the string literal the letters are the prefix of.
    fn identifier_or_prefixed_string(&mut self, first: i32, mode: usize) -> Token {
        let mut c = first;
        let (mut saw_b, mut saw_r, mut saw_u, mut saw_f) = (false, false, false, false);
        loop {
            if !(saw_b || saw_u || saw_f) && (is(c, b'b') || is(c, b'B')) {
                saw_b = true;
            } else if !(saw_b || saw_u || saw_r || saw_f) && (is(c, b'u') || is(c, b'U')) {
                saw_u = true;
            } else if !(saw_r || saw_u) && (is(c, b'r') || is(c, b'R')) {
                saw_r = true;
            } else if !(saw_f || saw_b || saw_u) && (is(c, b'f') || is(c, b'F')) {
                saw_f = true;
            } else {
                break;
            }
            c = self.nextc();
            if is(c, b'"') || is(c, b'\'') {
                if saw_f {
                    return self.fstring_start(c);
                }
                return self.string(c);
            }
        }
        let mut nonascii = false;
        while is_potential_identifier_char(c) {
            if c >= 128 {
                nonascii = true;
            }
            c = self.nextc();
        }
        self.backup(c);
        if nonascii && !self.verify_identifier() {
            return self.error_token();
        }
        let _ = mode;
        let span = self.span();
        let text = span.map(|(start, end)| &self.buf[start..end]);
        let kind = match text {
            Some(b"async") => TokenKind::Async,
            Some(b"await") => TokenKind::Await,
            _ => TokenKind::Name,
        };
        self.make(kind, span)
    }

    fn fstring_start(&mut self, quote: i32) -> Token {
        let mut quote_size = 1;
        self.first_lineno = self.lineno;
        self.multi_line_start = self.line_start;

        let after_quote = self.nextc();
        if after_quote == quote {
            let after_after_quote = self.nextc();
            if after_after_quote == quote {
                quote_size = 3;
            } else {
                self.backup(after_after_quote);
                self.backup(after_quote);
            }
        }
        if after_quote != quote {
            self.backup(after_quote);
        }

        if self.modes.len() >= MAXFSTRINGLEVEL {
            let kind = self.syntaxerror("too many nested f-strings");
            return self.make(kind, None);
        }
        let start = self.start.unwrap_or(self.cur);
        let first = self.buf.get(start).copied().unwrap_or(b'f').to_ascii_lowercase();
        let second = self.buf.get(start + 1).copied().unwrap_or(0).to_ascii_lowercase();
        let raw = if first == b'f' { second == b'r' } else { true };
        self.modes.push(Mode {
            kind: ModeKind::FString,
            curly_bracket_depth: 0,
            curly_bracket_expr_start_depth: -1,
            quote: quote as u8,
            quote_size,
            raw,
            start,
            multi_line_start: self.line_start,
            line_start: self.lineno,
            last_expr_ended: false,
        });
        self.make(TokenKind::FStringStart, self.span())
    }

    /// A string literal whose opening quote was just read.
    fn string(&mut self, quote: i32) -> Token {
        let mut quote_size = 1;
        let mut end_quote_size = 0;
        self.first_lineno = self.lineno;
        self.multi_line_start = self.line_start;

        let mut c = self.nextc();
        if c == quote {
            c = self.nextc();
            if c == quote {
                quote_size = 3;
            } else {
                end_quote_size = 1;
            }
        }
        if c != quote {
            self.backup(c);
        }

        while end_quote_size != quote_size {
            c = self.nextc();
            if self.done == Done::Error {
                return self.error_token();
            }
            if c == EOF || (quote_size == 1 && is(c, b'\n')) {
                self.cur = self.start.unwrap_or(self.cur) + 1;
                self.line_start = self.multi_line_start;
                let detected = self.lineno;
                self.lineno = self.first_lineno;

                if self.inside_fstring() {
                    let current = &self.modes[self.modes.len() - 1];
                    if current.quote as i32 == quote && current.quote_size == quote_size {
                        let kind = self.syntaxerror("f-string: expecting '}'");
                        return self.make(kind, None);
                    }
                }
                let kind = if quote_size == 3 {
                    self.syntaxerror(format!(
                        "unterminated triple-quoted string literal (detected at line {detected})"
                    ))
                } else {
                    self.syntaxerror(format!("unterminated string literal (detected at line {detected})"))
                };
                return self.make(kind, None);
            }
            if c == quote {
                end_quote_size += 1;
            } else {
                end_quote_size = 0;
                if is(c, b'\\') {
                    self.nextc();
                }
            }
        }
        self.make(TokenKind::String, self.span())
    }

    fn number_from(&mut self, entry: NumberEntry, first: i32) -> Token {
        match self.scan_number(entry, first) {
            Some(()) => self.make(TokenKind::Number, self.span()),
            None => self.error_token(),
        }
    }

    /// Reads a number; None with the error recorded when the text is no number.
    fn scan_number(&mut self, entry: NumberEntry, first: i32) -> Option<()> {
        let mut c = first;
        let mut stage = match entry {
            NumberEntry::Fraction => NumberStage::Fraction,
            NumberEntry::Start => NumberStage::Start,
        };
        if stage == NumberStage::Start {
            if is(c, b'0') {
                c = self.nextc();
                if is(c, b'x') || is(c, b'X') {
                    c = self.nextc();
                    loop {
                        if is(c, b'_') {
                            c = self.nextc();
                        }
                        if !is_xdigit(c) {
                            self.backup(c);
                            self.syntaxerror("invalid hexadecimal literal");
                            return None;
                        }
                        loop {
                            c = self.nextc();
                            if !is_xdigit(c) {
                                break;
                            }
                        }
                        if !is(c, b'_') {
                            break;
                        }
                    }
                    if !self.verify_end_of_number(c, "hexadecimal") {
                        return None;
                    }
                    stage = NumberStage::Done;
                } else if is(c, b'o') || is(c, b'O') {
                    c = self.nextc();
                    loop {
                        if is(c, b'_') {
                            c = self.nextc();
                        }
                        if c < b'0' as i32 || c >= b'8' as i32 {
                            if is_digit(c) {
                                self.syntaxerror(format!("invalid digit '{}' in octal literal", c as u8 as char));
                            } else {
                                self.backup(c);
                                self.syntaxerror("invalid octal literal");
                            }
                            return None;
                        }
                        loop {
                            c = self.nextc();
                            if !(b'0' as i32 <= c && c < b'8' as i32) {
                                break;
                            }
                        }
                        if !is(c, b'_') {
                            break;
                        }
                    }
                    if is_digit(c) {
                        self.syntaxerror(format!("invalid digit '{}' in octal literal", c as u8 as char));
                        return None;
                    }
                    if !self.verify_end_of_number(c, "octal") {
                        return None;
                    }
                    stage = NumberStage::Done;
                } else if is(c, b'b') || is(c, b'B') {
                    c = self.nextc();
                    loop {
                        if is(c, b'_') {
                            c = self.nextc();
                        }
                        if !is(c, b'0') && !is(c, b'1') {
                            if is_digit(c) {
                                self.syntaxerror(format!("invalid digit '{}' in binary literal", c as u8 as char));
                            } else {
                                self.backup(c);
                                self.syntaxerror("invalid binary literal");
                            }
                            return None;
                        }
                        loop {
                            c = self.nextc();
                            if !is(c, b'0') && !is(c, b'1') {
                                break;
                            }
                        }
                        if !is(c, b'_') {
                            break;
                        }
                    }
                    if is_digit(c) {
                        self.syntaxerror(format!("invalid digit '{}' in binary literal", c as u8 as char));
                        return None;
                    }
                    if !self.verify_end_of_number(c, "binary") {
                        return None;
                    }
                    stage = NumberStage::Done;
                } else {
                    let mut nonzero = false;
                    loop {
                        if is(c, b'_') {
                            c = self.nextc();
                            if !is_digit(c) {
                                self.backup(c);
                                self.syntaxerror("invalid decimal literal");
                                return None;
                            }
                        }
                        if !is(c, b'0') {
                            break;
                        }
                        c = self.nextc();
                    }
                    if is_digit(c) {
                        nonzero = true;
                        c = self.decimal_tail();
                        if c == 0 {
                            return None;
                        }
                    }
                    if is(c, b'.') {
                        c = self.nextc();
                        stage = NumberStage::Fraction;
                    } else if is(c, b'e') || is(c, b'E') {
                        stage = NumberStage::Exponent;
                    } else if is(c, b'j') || is(c, b'J') {
                        stage = NumberStage::Imaginary;
                    } else if nonzero {
                        self.backup(c);
                        self.syntaxerror(
                            "leading zeros in decimal integer literals are not permitted; \
                             use an 0o prefix for octal integers",
                        );
                        return None;
                    } else {
                        if !self.verify_end_of_number(c, "decimal") {
                            return None;
                        }
                        stage = NumberStage::Done;
                    }
                }
            } else {
                c = self.decimal_tail();
                if c == 0 {
                    return None;
                }
                if is(c, b'.') {
                    c = self.nextc();
                    stage = NumberStage::Fraction;
                } else {
                    stage = NumberStage::AfterFraction;
                }
            }
        }
        if stage == NumberStage::Fraction {
            if is_digit(c) {
                c = self.decimal_tail();
                if c == 0 {
                    return None;
                }
            }
            stage = NumberStage::AfterFraction;
        }
        if stage == NumberStage::AfterFraction {
            stage = if is(c, b'e') || is(c, b'E') {
                NumberStage::Exponent
            } else {
                NumberStage::AfterExponent
            };
        }
        if stage == NumberStage::Exponent {
            let e = c;
            c = self.nextc();
            if is(c, b'+') || is(c, b'-') {
                c = self.nextc();
                if !is_digit(c) {
                    self.backup(c);
                    self.syntaxerror("invalid decimal literal");
                    return None;
                }
            } else if !is_digit(c) {
                self.backup(c);
                if !self.verify_end_of_number(e, "decimal") {
                    return None;
                }
                self.backup(e);
                return Some(());
            }
            c = self.decimal_tail();
            if c == 0 {
                return None;
            }
            stage = NumberStage::AfterExponent;
        }
        if stage == NumberStage::AfterExponent {
            if is(c, b'j') || is(c, b'J') {
                stage = NumberStage::Imaginary;
            } else {
                if !self.verify_end_of_number(c, "decimal") {
                    return None;
                }
                stage = NumberStage::Done;
            }
        }
        if stage == NumberStage::Imaginary {
            c = self.nextc();
            if !self.verify_end_of_number(c, "imaginary") {
                return None;
            }
        }
        self.backup(c);
        Some(())
    }

    fn get_fstring_mode(&mut self, mode: usize) -> Token {
        let mut end_quote_size = 0;
        let mut unicode_escape = false;

        self.start = Some(self.cur);
        self.first_lineno = self.lineno;
        self.starting_col_offset = self.col_offset;

        let start_char = self.nextc();
        if is(start_char, b'{') {
            let peek1 = self.nextc();
            self.backup(peek1);
            self.backup(start_char);
            if !is(peek1, b'{') {
                self.modes[mode].curly_bracket_expr_start_depth += 1;
                if self.modes[mode].curly_bracket_expr_start_depth >= MAX_EXPR_NESTING {
                    let kind = self.syntaxerror("f-string: expressions nested too deeply");
                    return self.make(kind, None);
                }
                self.modes[mode].kind = ModeKind::Regular;
                return self.get_normal_mode(mode);
            }
        } else {
            self.backup(start_char);
        }

        let quote = self.modes[mode].quote as i32;
        let quote_size = self.modes[mode].quote_size;
        let mut at_end = true;
        for _ in 0..quote_size {
            let c = self.nextc();
            if c != quote {
                self.backup(c);
                at_end = false;
                break;
            }
        }
        if at_end {
            let token = self.make(TokenKind::FStringEnd, self.span());
            self.modes.pop();
            return token;
        }
        // Quotes read before a character that is none stay read, as the text of the string.

        self.multi_line_start = self.line_start;
        while end_quote_size != quote_size {
            let c = self.nextc();
            if self.done == Done::Error {
                return self.error_token();
            }
            let in_format_spec = self.modes[mode].last_expr_ended && self.modes[mode].inside_fstring_expr();

            if c == EOF || (quote_size == 1 && is(c, b'\n')) {
                if in_format_spec && is(c, b'\n') {
                    self.backup(c);
                    self.modes[mode].kind = ModeKind::Regular;
                    return self.make(TokenKind::FStringMiddle, self.span());
                }
                self.cur = self.modes[mode].start + 1;
                self.line_start = self.modes[mode].multi_line_start;
                let detected = self.lineno;
                self.lineno = self.modes[mode].line_start;
                let kind = if quote_size == 3 {
                    self.syntaxerror(format!(
                        "unterminated triple-quoted f-string literal (detected at line {detected})"
                    ))
                } else {
                    self.syntaxerror(format!("unterminated f-string literal (detected at line {detected})"))
                };
                return self.make(kind, None);
            }

            if c == quote {
                end_quote_size += 1;
                continue;
            }
            end_quote_size = 0;

            if is(c, b'{') {
                let peek = self.nextc();
                let span;
                if !is(peek, b'{') || in_format_spec {
                    self.backup(peek);
                    self.backup(c);
                    self.modes[mode].curly_bracket_expr_start_depth += 1;
                    if self.modes[mode].curly_bracket_expr_start_depth >= MAX_EXPR_NESTING {
                        let kind = self.syntaxerror("f-string: expressions nested too deeply");
                        return self.make(kind, None);
                    }
                    self.modes[mode].kind = ModeKind::Regular;
                    span = self.span();
                } else {
                    span = self.start.map(|start| (start, self.cur - 1));
                }
                return self.make(TokenKind::FStringMiddle, span);
            } else if is(c, b'}') {
                if unicode_escape {
                    return self.make(TokenKind::FStringMiddle, self.span());
                }
                let peek = self.nextc();
                let span;
                if is(peek, b'}') && !in_format_spec {
                    span = self.start.map(|start| (start, self.cur - 1));
                } else {
                    self.backup(peek);
                    self.backup(c);
                    self.modes[mode].kind = ModeKind::Regular;
                    span = self.span();
                }
                return self.make(TokenKind::FStringMiddle, span);
            } else if is(c, b'\\') {
                let mut peek = self.nextc();
                if is(peek, b'{') || is(peek, b'}') {
                    self.backup(peek);
                    continue;
                }
                if !self.modes[mode].raw && is(peek, b'N') {
                    peek = self.nextc();
                    if is(peek, b'{') {
                        unicode_escape = true;
                    } else {
                        self.backup(peek);
                    }
                }
            }
        }

        for _ in 0..quote_size {
            self.backup(quote);
        }
        self.make(TokenKind::FStringMiddle, self.span())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NumberEntry {
    Start,
    Fraction,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NumberStage {
    Start,
    Fraction,
    AfterFraction,
    Exponent,
    AfterExponent,
    Imaginary,
    Done,
}
