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

//! Parser of the expressions the evaluator accepts.
//!
//! ```text
//! expressions: expression (',' expression)* [',']          a tuple when a comma is written
//! expression:  disjunction ['if' disjunction 'else' expression]
//! disjunction: conjunction ('or' conjunction)*
//! conjunction: inversion ('and' inversion)*
//! inversion:   'not' inversion | comparison
//! comparison:  sum (('==' | '!=' | '<' | '<=' | '>' | '>=') sum)*
//! sum:         term (('+' | '-') term)*
//! term:        factor (('*' | '/' | '//' | '%') factor)*
//! factor:      ('+' | '-') factor | primary ['**' factor]
//! primary:     atom ('.' NAME | '(' [argument (',' argument)* [',']] ')')*
//! argument:    expression | NAME '=' expression            the ones with a name after the others
//! atom:        NAME | 'None' | 'True' | 'False' | NUMBER | STRING+
//!            | '(' [expression | expression ',' [expression (',' expression)* [',']]] ')'
//!            | '[' [expression (',' expression)* [',']] ']'
//! ```
//!
//! Numbers, strings, white space, comments and line joining are those of Python; names are ASCII; bytes,
//! imaginary numbers, `...` and f-strings are no literals of the subset.
//!
//! No other construct of Python is parsed. The first token the expression cannot go on with ends the reading:
//! where the token tells which construct was meant, the error is the `ValueError` that the evaluator of the
//! Python builder had for that construct, otherwise a `SyntaxError`. A construct outside the subset is
//! therefore an error wherever it is written, also in a branch that would not be evaluated.
//!
//! Python refuses a text that nests the rules of its grammar deeper than 6000. How many rules lie between a
//! node and an operand depends on the place of the operand: the second operand of `or` is read two rules
//! deeper than the first, an element of a list seven or eight rules below the list. Each function here takes
//! the depth of the rule it stands for and adds those distances on the way down, so that an expression is
//! refused here exactly when Python refuses it.

use super::ast::{BinOperator, BoolOperator, CmpOperator, Constant, Expr, ExprKind, Keyword, UnaryOperator};
use super::bigint::BigInt;
use super::object::PyValue;
use super::{PyException, PyResult};

/// Decimal digits of an integer Python converts from and to text (`sys.get_int_max_str_digits()`).
pub(crate) const MAX_STR_DIGITS: usize = 4300;
/// Depth of grammar rules at which Python gives up on a source text.
const MAX_RULE_DEPTH: u32 = 6000;
/// Depth of open brackets at which Python gives up on a source text.
const MAX_BRACKETS: usize = 200;
/// Rules Python enters below an expression before it knows that none is written there.
const MISSING: u32 = 23;

/// Words that are no names.
const KEYWORDS: [&str; 35] = [
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del",
    "elif", "else", "except", "finally", "for", "from", "global", "if", "import", "in", "is", "lambda", "nonlocal",
    "not", "or", "pass", "raise", "return", "try", "while", "with", "yield",
];
/// Operators and delimiters, an operator before the ones that start it.
const OPERATORS: [&str; 30] = [
    "**", "//", "==", "!=", "<=", ">=", "<<", ">>", ":=", "(", ")", "[", "]", "{", "}", ",", ".", "+", "-", "*", "/",
    "%", "<", ">", "=", "~", "|", "^", "&", "@",
];
/// Escape sequences of one letter and the characters they stand for.
const ESCAPES: [(char, char); 10] = [
    ('\\', '\\'),
    ('\'', '\''),
    ('"', '"'),
    ('a', '\u{7}'),
    ('b', '\u{8}'),
    ('f', '\u{c}'),
    ('n', '\n'),
    ('r', '\r'),
    ('t', '\t'),
    ('v', '\u{b}'),
];
/// Words that may follow a number without a space.
const WORDS_AFTER_NUMBER: [&str; 8] = ["and", "else", "for", "if", "in", "is", "not", "or"];

#[derive(Debug, PartialEq)]
enum Token {
    Name(String),
    Int(BigInt),
    Float(f64),
    Str(String),
    /// An operator, a delimiter or a reserved word.
    Op(&'static str),
    /// A literal outside the subset: the message of the error for it.
    Unsupported(String),
    /// The end of the line that holds the expression.
    Newline,
    End,
}

/// Splitter of the source text into tokens.
struct Lexer<'a> {
    source: &'a str,
    pos: usize,
    /// Where the token read last starts.
    start: usize,
    /// Open brackets, the innermost last.
    brackets: Vec<u8>,
    /// Whether the next token starts a line.
    line_start: bool,
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

impl<'a> Lexer<'a> {
    fn peek(&self) -> Option<u8> {
        self.source.as_bytes().get(self.pos).copied()
    }

    fn at_digit(&self) -> bool {
        self.peek().map_or(false, |byte| byte.is_ascii_digit())
    }

    /// The error of a text that is no expression, with the line of a position.
    fn syntax_error(&self, pos: usize) -> PyException {
        let line = 1 + self.source.as_bytes()[..pos]
            .iter()
            .filter(|byte| **byte == b'\n')
            .count();
        PyException::new("SyntaxError", format!("invalid syntax (<unknown>, line {line})"))
    }

    fn error(&self) -> PyException {
        self.syntax_error(self.pos)
    }

    /// Skips a backslash and the line end it joins; more text has to follow.
    fn continuation(&mut self) -> PyResult<()> {
        let bytes = self.source.as_bytes();
        if bytes.get(self.pos + 1) != Some(&b'\n') || self.pos + 2 >= bytes.len() {
            return Err(self.error());
        }
        self.pos += 2;
        Ok(())
    }

    /// Skips the white space a line starts with and tells whether it indents the line. A form feed starts
    /// the count again; a line joined by a backslash is indented as the line before the backslash was.
    fn indentation(&mut self) -> PyResult<bool> {
        let mut indented = false;
        let mut joined = false;
        loop {
            match self.peek() {
                Some(b' ' | b'\t') => indented = true,
                Some(0x0c) => indented = false,
                Some(b'\\') => {
                    joined |= indented;
                    self.continuation()?;
                    continue;
                }
                _ => return Ok(indented || joined),
            }
            self.pos += 1;
        }
    }

    fn next(&mut self) -> PyResult<Token> {
        loop {
            // A line of white space or of a comment is no line of the expression.
            let mut blank = false;
            if self.line_start {
                self.line_start = false;
                let indented = self.indentation()?;
                blank = matches!(self.peek(), Some(b'#' | b'\n'));
                if indented && !blank && self.brackets.is_empty() {
                    return Err(self.error());
                }
            }
            loop {
                while matches!(self.peek(), Some(b' ' | b'\t' | 0x0c)) {
                    self.pos += 1;
                }
                if self.peek() == Some(b'#') {
                    while !matches!(self.peek(), Some(b'\n') | None) {
                        self.pos += 1;
                    }
                }
                self.start = self.pos;
                let Some(byte) = self.peek() else {
                    return if self.brackets.is_empty() {
                        Ok(Token::End)
                    } else {
                        Err(self.error())
                    };
                };
                match byte {
                    b'\n' => {
                        self.pos += 1;
                        self.line_start = true;
                        if blank || !self.brackets.is_empty() {
                            break;
                        }
                        return Ok(Token::Newline);
                    }
                    b'\\' => self.continuation()?,
                    b'\'' | b'"' => return self.string(false),
                    b'.' if self
                        .source
                        .as_bytes()
                        .get(self.pos + 1)
                        .map_or(false, u8::is_ascii_digit) =>
                    {
                        return self.number();
                    }
                    _ if byte.is_ascii_digit() => return self.number(),
                    _ if is_word_byte(byte) => return self.word(),
                    _ => return self.operator(),
                }
            }
        }
    }

    /// A name, a reserved word, or the string literal the letters are the prefix of.
    fn word(&mut self) -> PyResult<Token> {
        let source = self.source;
        while self.peek().map_or(false, is_word_byte) {
            self.pos += 1;
        }
        let word = &source[self.start..self.pos];
        if matches!(self.peek(), Some(b'\'' | b'"')) {
            match word.to_ascii_lowercase().as_str() {
                "r" => return self.string(true),
                "u" => return self.string(false),
                "b" | "br" | "rb" => return Ok(Token::Unsupported("unsupported constant: bytes literal".to_string())),
                "f" | "fr" | "rf" => {
                    return Ok(Token::Unsupported(
                        "unsupported expression element: JoinedStr".to_string(),
                    ));
                }
                _ => {}
            }
        }
        Ok(match KEYWORDS.iter().find(|keyword| **keyword == word) {
            Some(keyword) => Token::Op(keyword),
            None => Token::Name(word.to_string()),
        })
    }

    fn operator(&mut self) -> PyResult<Token> {
        let rest = &self.source.as_bytes()[self.pos..];
        if rest.starts_with(b"...") {
            return Ok(Token::Unsupported("unsupported constant: Ellipsis".to_string()));
        }
        let Some(operator) = OPERATORS.iter().find(|operator| rest.starts_with(operator.as_bytes())) else {
            return Err(self.error());
        };
        match rest[0] {
            b'(' | b'[' | b'{' => {
                if self.brackets.len() >= MAX_BRACKETS {
                    return Err(self.error());
                }
                self.brackets.push(rest[0]);
            }
            b')' | b']' | b'}' => {
                let open = self.brackets.pop();
                if !matches!(
                    (open, rest[0]),
                    (Some(b'('), b')') | (Some(b'['), b']') | (Some(b'{'), b'}')
                ) {
                    return Err(self.error());
                }
            }
            _ => {}
        }
        self.pos += operator.len();
        Ok(Token::Op(operator))
    }

    /// Reads digits with single underscores between them, from a digit on.
    fn digits(&mut self) -> PyResult<()> {
        loop {
            while self.at_digit() {
                self.pos += 1;
            }
            if self.peek() != Some(b'_') {
                return Ok(());
            }
            self.pos += 1;
            if !self.at_digit() {
                return Err(self.error());
            }
        }
    }

    fn number(&mut self) -> PyResult<Token> {
        let source = self.source;
        let bytes = source.as_bytes();
        let radix = match (bytes[self.pos], bytes.get(self.pos + 1).map(u8::to_ascii_lowercase)) {
            (b'0', Some(b'x')) => 16,
            (b'0', Some(b'o')) => 8,
            (b'0', Some(b'b')) => 2,
            _ => 10,
        };
        let mut float = false;
        let mut imaginary = false;
        if radix == 10 {
            if self.at_digit() {
                self.digits()?;
            }
            if self.peek() == Some(b'.') {
                self.pos += 1;
                float = true;
                if self.at_digit() {
                    self.digits()?;
                }
            }
            if matches!(self.peek(), Some(b'e' | b'E')) {
                let signed = matches!(bytes.get(self.pos + 1), Some(b'+' | b'-'));
                let exponent = self.pos + 1 + usize::from(signed);
                if bytes.get(exponent).map_or(false, u8::is_ascii_digit) {
                    self.pos = exponent;
                    self.digits()?;
                    float = true;
                } else if signed {
                    return Err(self.error());
                }
            }
            if matches!(self.peek(), Some(b'j' | b'J')) {
                self.pos += 1;
                imaginary = true;
            }
        } else {
            let is_digit = |byte: Option<u8>| byte.map_or(false, |byte| (byte as char).is_digit(radix));
            self.pos += 2;
            loop {
                if self.peek() == Some(b'_') {
                    self.pos += 1;
                }
                if !is_digit(self.peek()) {
                    return Err(self.error());
                }
                while is_digit(self.peek()) {
                    self.pos += 1;
                }
                if self.peek() != Some(b'_') {
                    break;
                }
            }
        }
        // A letter or digit may follow only as the start of an operator word: `1if x else 2`.
        let word_end = bytes[self.pos..]
            .iter()
            .position(|byte| !is_word_byte(*byte))
            .map_or(bytes.len(), |length| self.pos + length);
        if word_end > self.pos && !WORDS_AFTER_NUMBER.contains(&&source[self.pos..word_end]) {
            return Err(self.error());
        }

        let text: String = source[self.start..self.pos].chars().filter(|c| *c != '_').collect();
        let invalid = || self.error();
        if radix != 10 {
            return BigInt::parse_radix(&text.as_bytes()[2..], radix)
                .map(Token::Int)
                .ok_or_else(invalid);
        }
        if imaginary {
            let part: f64 = text[..text.len() - 1].parse().map_err(|_| invalid())?;
            let constant = PyValue::Complex(0.0, part).repr()?;
            return Ok(Token::Unsupported(format!("unsupported constant: {constant}")));
        }
        if !float {
            if text.bytes().all(|byte| byte == b'0') {
                // Zeros alone are an integer, whatever their number.
                return Ok(Token::Int(BigInt::zero()));
            }
            if !text.starts_with('0') {
                if text.len() > MAX_STR_DIGITS {
                    return Err(invalid());
                }
                return BigInt::parse_radix(text.as_bytes(), 10)
                    .map(Token::Int)
                    .ok_or_else(invalid);
            }
            // Digits after a zero are no integer. Python reads them as a float where the word `else`
            // follows them, by the rule of the exponent letter.
            if self.peek() != Some(b'e') {
                return Err(invalid());
            }
        }
        text.parse().map(Token::Float).map_err(|_| invalid())
    }

    /// A string literal from its opening quote on.
    fn string(&mut self, raw: bool) -> PyResult<Token> {
        let source = self.source;
        let bytes = source.as_bytes();
        let quote = bytes[self.pos];
        let width = if bytes[self.pos..].starts_with(&[quote; 3]) {
            3
        } else {
            1
        };
        let body_start = self.pos + width;
        let mut pos = body_start;
        // Closing quotes read in a row.
        let mut closing = 0;
        while closing < width {
            match bytes.get(pos) {
                None => return Err(self.error()),
                Some(b'\n') if width == 1 => return Err(self.error()),
                Some(byte) if *byte == quote => closing += 1,
                Some(b'\\') => {
                    closing = 0;
                    pos += 1;
                }
                Some(_) => closing = 0,
            }
            pos += 1;
        }
        self.pos = pos;
        let body = &source[body_start..pos - width];
        if raw || !body.contains('\\') {
            return Ok(Token::Str(body.to_string()));
        }
        self.unescape(body).map(Token::Str)
    }

    /// Text of a literal body with escape sequences.
    fn unescape(&self, body: &str) -> PyResult<String> {
        let mut out = String::with_capacity(body.len());
        let mut chars = body.chars();
        while let Some(c) = chars.next() {
            if c != '\\' {
                out.push(c);
                continue;
            }
            let escape = chars.next().ok_or_else(|| self.error())?;
            if let Some((_, c)) = ESCAPES.iter().find(|(letter, _)| *letter == escape) {
                out.push(*c);
                continue;
            }
            let digits = match escape {
                '\n' => continue,
                '0'..='7' => {
                    let mut value = escape as u32 - '0' as u32;
                    for _ in 0..2 {
                        match chars.clone().next().and_then(|c| c.to_digit(8)) {
                            Some(digit) => value = value * 8 + digit,
                            None => break,
                        }
                        chars.next();
                    }
                    out.extend(char::from_u32(value));
                    continue;
                }
                'x' => 2,
                'u' => 4,
                'U' => 8,
                'N' => {
                    let rest = chars.as_str();
                    return Err(match rest.strip_prefix('{').and_then(|name| name.find('}')) {
                        Some(length) if length > 0 => {
                            PyException::value_error("a \\N{...} character name escape is not supported")
                        }
                        _ => self.error(),
                    });
                }
                other => {
                    out.push('\\');
                    out.push(other);
                    continue;
                }
            };
            let mut value = 0u32;
            for _ in 0..digits {
                let digit = chars.next().filter(char::is_ascii).and_then(|c| c.to_digit(16));
                value = (value << 4) | digit.ok_or_else(|| self.error())?;
            }
            match char::from_u32(value) {
                Some(c) => out.push(c),
                None if value > 0x10ffff => return Err(self.error()),
                None => {
                    return Err(PyException::value_error(format!(
                        "a string holding the surrogate U+{value:04X} is not supported"
                    )));
                }
            }
        }
        Ok(out)
    }
}

/// A sign or the base of a power that waits for the operand to its right.
enum Prefix {
    Sign(UnaryOperator),
    Base(Expr),
}

fn node(kind: ExprKind) -> Expr {
    Expr::new(kind)
}

fn binary(left: Expr, op: BinOperator, right: Expr) -> Expr {
    node(ExprKind::BinOp {
        left: Box::new(left),
        op,
        right: Box::new(right),
    })
}

fn unary(op: UnaryOperator, operand: Expr) -> Expr {
    node(ExprKind::UnaryOp {
        op,
        operand: Box::new(operand),
    })
}

fn unsupported_element(name: &str) -> PyException {
    PyException::value_error(format!("unsupported expression element: {name}"))
}

fn unsupported_comparison(name: &str) -> PyException {
    PyException::value_error(format!("unsupported comparison: {name}"))
}

struct Parser<'a> {
    lexer: Lexer<'a>,
    /// The token not taken yet and where it starts.
    token: Token,
    start: usize,
    /// The token after it, when it was looked at.
    peeked: Option<(Token, usize)>,
}

/// Parses *source* as `ast.parse(source, mode="eval")` reads the expressions of the subset, and returns the
/// body of the tree.
pub(crate) fn parse_expression(source: &str) -> PyResult<Expr> {
    // Python reads CR and CR LF as line ends.
    let source = source.replace("\r\n", "\n").replace('\r', "\n");
    let mut parser = Parser {
        lexer: Lexer {
            source: &source,
            pos: 0,
            start: 0,
            brackets: Vec::new(),
            line_start: true,
        },
        token: Token::End,
        start: 0,
        peeked: None,
    };
    if source.contains('\0') {
        return Err(parser.lexer.error());
    }
    parser.advance()?;
    let tree = parser.expressions()?;
    while parser.token == Token::Newline {
        parser.advance()?;
    }
    if parser.token != Token::End {
        return Err(parser.unexpected());
    }
    Ok(tree)
}

impl Parser<'_> {
    fn advance(&mut self) -> PyResult<()> {
        (self.token, self.start) = match self.peeked.take() {
            Some(peeked) => peeked,
            None => (self.lexer.next()?, self.lexer.start),
        };
        Ok(())
    }

    fn at(&self, operator: &str) -> bool {
        matches!(self.token, Token::Op(text) if text == operator)
    }

    /// Takes the operator or reserved word when the reader stands on it.
    fn take(&mut self, operator: &str) -> PyResult<bool> {
        let found = self.at(operator);
        if found {
            self.advance()?;
        }
        Ok(found)
    }

    fn expect(&mut self, operator: &str) -> PyResult<()> {
        if self.take(operator)? {
            Ok(())
        } else {
            Err(self.unexpected())
        }
    }

    /// Whether the token after the current one is the operator.
    fn followed_by(&mut self, operator: &str) -> PyResult<bool> {
        if self.peeked.is_none() {
            self.peeked = Some((self.lexer.next()?, self.lexer.start));
        }
        Ok(matches!(&self.peeked, Some((Token::Op(text), _)) if *text == operator))
    }

    /// The error of the token the expression cannot go on with: where the token tells the construct of
    /// Python that was meant, the error the evaluator has for that construct.
    fn unexpected(&self) -> PyException {
        let element = match &self.token {
            Token::Unsupported(message) => return PyException::value_error(message.clone()),
            Token::Op("~") => "UnaryOp",
            Token::Op("|" | "^" | "&" | "<<" | ">>" | "@") => "BinOp",
            Token::Op("[") => "Subscript",
            Token::Op("*") => "Starred",
            Token::Op("{") => "Dict or Set",
            Token::Op(":=") => "NamedExpr",
            Token::Op("lambda") => "Lambda",
            Token::Op("await") => "Await",
            Token::Op("yield") => "Yield",
            Token::Op("for") if self.lexer.brackets.last() == Some(&b'[') => "ListComp",
            Token::Op("for") if self.lexer.brackets.last() == Some(&b'(') => "GeneratorExp",
            _ => return self.lexer.syntax_error(self.start),
        };
        unsupported_element(element)
    }

    /// Refuses the expression when Python would have to nest its rules deeper than it does.
    fn reach(&self, depth: u32) -> PyResult<()> {
        if depth > MAX_RULE_DEPTH {
            return Err(PyException::new(
                "MemoryError",
                "Parser stack overflowed - Python source too complex to parse",
            ));
        }
        Ok(())
    }

    /// The whole text: Python reads its first expression three rules deep, the ones after a comma five.
    fn expressions(&mut self) -> PyResult<Expr> {
        let first = self.expression(3)?;
        if !self.at(",") {
            return Ok(first);
        }
        let mut elts = vec![first];
        while self.take(",")? {
            if matches!(self.token, Token::Newline | Token::End) {
                // After a last comma Python looks for one more expression.
                self.reach(5 + MISSING)?;
                break;
            }
            elts.push(self.expression(5)?);
        }
        Ok(node(ExprKind::Tuple(elts)))
    }

    fn expression(&mut self, mut depth: u32) -> PyResult<Expr> {
        // `a if b else c if d else e` nests to the right: the conditions wait for what follows them.
        let mut open = Vec::new();
        let mut value = loop {
            let body = self.disjunction(depth + 1)?;
            if !self.take("if")? {
                break body;
            }
            let test = self.disjunction(depth + 1)?;
            self.expect("else")?;
            open.push((test, body));
            depth += 1;
        };
        while let Some((test, body)) = open.pop() {
            value = node(ExprKind::IfExp {
                test: Box::new(test),
                body: Box::new(body),
                orelse: Box::new(value),
            });
        }
        Ok(value)
    }

    /// The operands after an `or`, and after an `and` below, are read two rules deeper than the first.
    fn disjunction(&mut self, depth: u32) -> PyResult<Expr> {
        let first = self.conjunction(depth + 1)?;
        if !self.at("or") {
            return Ok(first);
        }
        let mut values = vec![first];
        while self.take("or")? {
            values.push(self.conjunction(depth + 3)?);
        }
        Ok(node(ExprKind::BoolOp {
            op: BoolOperator::Or,
            values,
        }))
    }

    fn conjunction(&mut self, depth: u32) -> PyResult<Expr> {
        let first = self.inversion(depth + 1)?;
        if !self.at("and") {
            return Ok(first);
        }
        let mut values = vec![first];
        while self.take("and")? {
            values.push(self.inversion(depth + 3)?);
        }
        Ok(node(ExprKind::BoolOp {
            op: BoolOperator::And,
            values,
        }))
    }

    fn inversion(&mut self, depth: u32) -> PyResult<Expr> {
        let mut negations = 0;
        while self.take("not")? {
            negations += 1;
        }
        let mut value = self.comparison(depth + negations + 1)?;
        for _ in 0..negations {
            value = unary(UnaryOperator::Not, value);
        }
        Ok(value)
    }

    /// Between a comparison and a sum lie the rules of the operators `|`, `^`, `&`, `<<` and `>>`; the
    /// operands after a comparison operator are read three rules deeper than the first.
    fn comparison(&mut self, depth: u32) -> PyResult<Expr> {
        let left = self.sum(depth + 9)?;
        let mut ops = Vec::new();
        let mut comparators = Vec::new();
        loop {
            let op = match self.token {
                Token::Op("==") => CmpOperator::Eq,
                Token::Op("!=") => CmpOperator::NotEq,
                Token::Op("<") => CmpOperator::Lt,
                Token::Op("<=") => CmpOperator::LtE,
                Token::Op(">") => CmpOperator::Gt,
                Token::Op(">=") => CmpOperator::GtE,
                Token::Op("in") => return Err(unsupported_comparison("In")),
                Token::Op("is") => {
                    self.advance()?;
                    return Err(unsupported_comparison(if self.at("not") { "IsNot" } else { "Is" }));
                }
                Token::Op("not") => {
                    self.advance()?;
                    return Err(if self.at("in") {
                        unsupported_comparison("NotIn")
                    } else {
                        self.unexpected()
                    });
                }
                _ => break,
            };
            self.advance()?;
            ops.push(op);
            comparators.push(self.sum(depth + 12)?);
        }
        if ops.is_empty() {
            return Ok(left);
        }
        Ok(node(ExprKind::Compare {
            left: Box::new(left),
            ops,
            comparators,
        }))
    }

    fn sum(&mut self, depth: u32) -> PyResult<Expr> {
        let mut value = self.term(depth + 2)?;
        loop {
            let op = match self.token {
                Token::Op("+") => BinOperator::Add,
                Token::Op("-") => BinOperator::Sub,
                _ => return Ok(value),
            };
            self.advance()?;
            value = binary(value, op, self.term(depth + 2)?);
        }
    }

    fn term(&mut self, depth: u32) -> PyResult<Expr> {
        let mut value = self.factor(depth + 2)?;
        loop {
            let op = match self.token {
                Token::Op("*") => BinOperator::Mult,
                Token::Op("/") => BinOperator::Div,
                Token::Op("//") => BinOperator::FloorDiv,
                Token::Op("%") => BinOperator::Mod,
                _ => return Ok(value),
            };
            self.advance()?;
            value = binary(value, op, self.factor(depth + 2)?);
        }
    }

    /// A sign is one rule; the base of a power lies three rules below the factor, its exponent two.
    fn factor(&mut self, mut depth: u32) -> PyResult<Expr> {
        // `-a ** -b ** c` nests to the right: the signs and the bases wait for what follows them.
        let mut open = Vec::new();
        let mut value = loop {
            loop {
                let op = match self.token {
                    Token::Op("+") => UnaryOperator::UAdd,
                    Token::Op("-") => UnaryOperator::USub,
                    _ => break,
                };
                self.advance()?;
                open.push(Prefix::Sign(op));
                depth += 1;
            }
            let base = self.primary(depth + 3)?;
            if !self.take("**")? {
                break base;
            }
            open.push(Prefix::Base(base));
            depth += 2;
        };
        while let Some(prefix) = open.pop() {
            value = match prefix {
                Prefix::Sign(op) => unary(op, value),
                Prefix::Base(base) => binary(base, BinOperator::Pow, value),
            };
        }
        Ok(value)
    }

    fn primary(&mut self, depth: u32) -> PyResult<Expr> {
        let mut value = self.atom(depth + 2)?;
        loop {
            if self.take(".")? {
                let Token::Name(attr) = &self.token else {
                    return Err(self.unexpected());
                };
                let attr = attr.clone();
                self.advance()?;
                value = node(ExprKind::Attribute {
                    value: Box::new(value),
                    attr,
                });
            } else if self.take("(")? {
                value = self.call(value, depth)?;
            } else {
                return Ok(value);
            }
        }
    }

    /// The arguments of a call and its closing parenthesis; *depth* is that of the primary.
    ///
    /// Python reads the first argument four rules below the primary, where it tries a generator expression,
    /// and the other positional ones eight rules below it. The value of a keyword argument is read seven
    /// rules below, one more after positional arguments and one more after another keyword argument.
    fn call(&mut self, func: Expr, depth: u32) -> PyResult<Expr> {
        let mut args = Vec::new();
        let mut keywords: Vec<Keyword> = Vec::new();
        loop {
            if self.at(")") {
                if keywords.is_empty() {
                    // Before the parenthesis Python looks for one more positional argument.
                    self.reach(depth + if args.is_empty() { 4 } else { 8 } + MISSING)?;
                }
                break;
            }
            if self.at("**") {
                return Err(PyException::value_error("keyword unpacking is not supported"));
            }
            let named = matches!(self.token, Token::Name(_)) && self.followed_by("=")?;
            match std::mem::replace(&mut self.token, Token::End) {
                Token::Name(arg) if named => {
                    self.advance()?;
                    self.advance()?;
                    let value = depth + 7 + u32::from(!args.is_empty()) + u32::from(!keywords.is_empty());
                    keywords.push(Keyword {
                        arg,
                        value: self.expression(value)?,
                    });
                }
                other => {
                    self.token = other;
                    if !keywords.is_empty() {
                        // A positional argument after a keyword argument.
                        return Err(self.unexpected());
                    }
                    args.push(self.expression(depth + if args.is_empty() { 4 } else { 8 })?);
                }
            }
            if !self.take(",")? {
                break;
            }
        }
        self.expect(")")?;
        Ok(node(ExprKind::Call {
            func: Box::new(func),
            args,
            keywords,
        }))
    }

    fn atom(&mut self, depth: u32) -> PyResult<Expr> {
        // Python tries a name and the three constant words first, then a string, which takes it one rule
        // deeper, or four when it is one, then a number.
        let (constant, depth) = match std::mem::replace(&mut self.token, Token::End) {
            Token::Name(name) => {
                self.reach(depth)?;
                self.advance()?;
                return Ok(node(ExprKind::Name(name)));
            }
            Token::Op("None") => (Constant::None, depth),
            Token::Op("True") => (Constant::Bool(true), depth),
            Token::Op("False") => (Constant::Bool(false), depth),
            Token::Int(value) => (Constant::Int(value), depth + 1),
            Token::Float(value) => (Constant::Float(value), depth + 1),
            Token::Str(mut text) => {
                self.advance()?;
                while let Token::Str(more) = &self.token {
                    text.push_str(more);
                    self.advance()?;
                }
                self.reach(depth + 4)?;
                return Ok(node(ExprKind::Constant(Constant::Str(text))));
            }
            Token::Op("(") => {
                self.advance()?;
                return self.parenthesized(depth);
            }
            Token::Op("[") => {
                self.advance()?;
                return self.list(depth);
            }
            other => {
                self.token = other;
                return Err(self.unexpected());
            }
        };
        self.reach(depth)?;
        self.advance()?;
        Ok(node(ExprKind::Constant(constant)))
    }

    /// A parenthesized expression or a tuple, after the opening parenthesis; *depth* is that of the atom.
    /// Python reads the first expression six rules below it, the second eight and the others nine.
    fn parenthesized(&mut self, depth: u32) -> PyResult<Expr> {
        if self.take(")")? {
            self.reach(depth + 6 + MISSING)?;
            return Ok(node(ExprKind::Tuple(Vec::new())));
        }
        let first = self.expression(depth + 6)?;
        if !self.at(",") {
            self.expect(")")?;
            return Ok(first);
        }
        let mut elts = vec![first];
        while self.take(",")? {
            let element = depth + if elts.len() == 1 { 8 } else { 9 };
            if self.at(")") {
                self.reach(element + MISSING)?;
                break;
            }
            elts.push(self.expression(element)?);
        }
        self.expect(")")?;
        Ok(node(ExprKind::Tuple(elts)))
    }

    /// A list, after the opening bracket; *depth* is that of the atom. Python reads the first element seven
    /// rules below it and the others eight.
    fn list(&mut self, depth: u32) -> PyResult<Expr> {
        let mut elts = Vec::new();
        loop {
            let element = depth + if elts.is_empty() { 7 } else { 8 };
            if self.at("]") {
                self.reach(element + MISSING)?;
                break;
            }
            elts.push(self.expression(element)?);
            if !self.take(",")? {
                break;
            }
        }
        self.expect("]")?;
        Ok(node(ExprKind::List(elts)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tree in prefix form.
    fn show(expr: &Expr) -> String {
        let list = |head: &str, items: &[Expr]| {
            let mut out = format!("({head}");
            for item in items {
                out.push(' ');
                out.push_str(&show(item));
            }
            out + ")"
        };
        match &expr.kind {
            ExprKind::Constant(Constant::Int(value)) => value.to_decimal_string(),
            ExprKind::Constant(Constant::Str(value)) => format!("{value:?}"),
            ExprKind::Constant(constant) => format!("{constant:?}"),
            ExprKind::Name(name) => name.clone(),
            ExprKind::Attribute { value, attr } => format!("(. {} {attr})", show(value)),
            ExprKind::BinOp { left, op, right } => format!("({op:?} {} {})", show(left), show(right)),
            ExprKind::UnaryOp { op, operand } => format!("({op:?} {})", show(operand)),
            ExprKind::BoolOp { op, values } => list(&format!("{op:?}"), values),
            ExprKind::Compare { left, ops, comparators } => {
                let mut out = format!("(Compare {}", show(left));
                for (op, comparator) in ops.iter().zip(comparators) {
                    out.push_str(&format!(" {op:?} {}", show(comparator)));
                }
                out + ")"
            }
            ExprKind::IfExp { test, body, orelse } => format!("(If {} {} {})", show(test), show(body), show(orelse)),
            ExprKind::List(elts) => list("List", elts),
            ExprKind::Tuple(elts) => list("Tuple", elts),
            ExprKind::Call { func, args, keywords } => {
                let mut out = list(&format!("Call {}", show(func)), args);
                out.pop();
                for keyword in keywords {
                    out.push_str(&format!(" {}={}", keyword.arg, show(&keyword.value)));
                }
                out + ")"
            }
        }
    }

    fn parsed(source: &str) -> String {
        match parse_expression(source) {
            Ok(tree) => show(&tree),
            Err(error) => format!("{}: {}", error.class, error.message),
        }
    }

    const SYNTAX_ERROR: &str = "SyntaxError: invalid syntax (<unknown>, line 1)";

    #[test]
    fn operators_bind_as_in_python() {
        for (source, tree) in [
            ("-2 ** 2", "(USub (Pow 2 2))"),
            ("2 ** -1", "(Pow 2 (USub 1))"),
            ("2 ** 3 ** 2", "(Pow 2 (Pow 3 2))"),
            ("-a ** -b ** +c", "(USub (Pow a (USub (Pow b (UAdd c)))))"),
            ("1 - 2 - 3", "(Sub (Sub 1 2) 3)"),
            (
                "1 + 2 * 3 // 4 % 5 / 6",
                "(Add 1 (Div (Mod (FloorDiv (Mult 2 3) 4) 5) 6))",
            ),
            ("not a == b", "(Not (Compare a Eq b))"),
            ("not not a", "(Not (Not a))"),
            ("a < b <= c != d > e >= f", "(Compare a Lt b LtE c NotEq d Gt e GtE f)"),
            ("a or b and not c or d", "(Or a (And b (Not c)) d)"),
            ("a if b else c if d else e", "(If b a (If d c e))"),
            (
                "a or b if c < d else e, f",
                "(Tuple (If (Compare c Lt d) (Or a b) e) f)",
            ),
            ("1,", "(Tuple 1)"),
            ("()", "(Tuple)"),
            ("(1)", "1"),
            ("(1,)", "(Tuple 1)"),
            ("(1, 2,)", "(Tuple 1 2)"),
            ("[]", "(List)"),
            ("[1, [2,],]", "(List 1 (List 2))"),
            ("f()", "(Call f)"),
            ("math.pi", "(. math pi)"),
            (
                "f(1, 2,).x(a=3, b=4,)(5, c=6)",
                "(Call (Call (. (Call f 1 2) x) a=3 b=4) 5 c=6)",
            ),
            ("None is_ True", SYNTAX_ERROR),
            ("True if False else None", "(If Bool(false) Bool(true) None)"),
        ] {
            assert_eq!(parsed(source), tree, "{source}");
        }
    }

    #[test]
    fn literals_have_the_value_python_reads() {
        for (source, tree) in [
            ("1_000", "1000"),
            ("0x_fF", "255"),
            ("0o17", "15"),
            ("0B1_0", "2"),
            ("00_0", "0"),
            ("1.", "Float(1.0)"),
            (".5e1", "Float(5.0)"),
            ("1_0.2_5E-1_0", "Float(1.025e-9)"),
            ("09.5", "Float(9.5)"),
            ("1e400", "Float(inf)"),
            ("1if 2else 3", "(If 2 1 3)"),
            ("0x1for 2", "(Or 31 2)"),
            ("1 if 09else 2", "(If Float(9.0) 1 2)"),
            ("'a' \"b\" '''c\nd''' r'\\n' U'\\n'", "\"abc\\nd\\\\n\\n\""),
            ("'\\x41\\u00e9\\U0001F600\\101\\7\\q\\\n'", "\"Aé😀A\\u{7}\\\\q\""),
            ("'\\''", "\"'\""),
            ("''", "\"\""),
        ] {
            assert_eq!(parsed(source), tree, "{source}");
        }
        for source in [
            "09",
            "1__0",
            "1_",
            "0x",
            "0b2",
            "0o8",
            "1e",
            "1e+",
            "1._5",
            "1a",
            "1.real",
            "0_x1",
            "'a",
            "'a\nb'",
            "'\\x4'",
            "'\\U00110000'",
            "'\\N{}'",
            "'''a''",
            "ur'a'",
            "'a' 1",
        ] {
            assert_eq!(parsed(source), SYNTAX_ERROR, "{source}");
        }
        assert_eq!(parsed(&"9".repeat(MAX_STR_DIGITS)).len(), MAX_STR_DIGITS);
        assert_eq!(parsed(&"9".repeat(MAX_STR_DIGITS + 1)), SYNTAX_ERROR);
        assert_eq!(parsed(&"0".repeat(MAX_STR_DIGITS + 1)), "0");
    }

    #[test]
    fn white_space_comments_and_joined_lines_are_those_of_python() {
        for (source, tree) in [
            ("1 +\t2\x0c# a comment", "(Add 1 2)"),
            ("1 + \\\n 2", "(Add 1 2)"),
            ("(1,\n\n  # between the lines\n 2)", "(Tuple 1 2)"),
            ("f(\r\n1\r)", "(Call f 1)"),
            ("# before\n\n1\n\n  # after", "1"),
            ("\\\n1", "1"),
            ("1 \\", SYNTAX_ERROR),
            ("1 + \\ \n 2", SYNTAX_ERROR),
            ("1 +\n2", "SyntaxError: invalid syntax (<unknown>, line 1)"),
            ("1\n2", "SyntaxError: invalid syntax (<unknown>, line 2)"),
            ("# before\n 1", "SyntaxError: invalid syntax (<unknown>, line 2)"),
            ("\\\n 1", "SyntaxError: invalid syntax (<unknown>, line 2)"),
            ("", SYNTAX_ERROR),
            ("1\0", SYNTAX_ERROR),
            ("é", SYNTAX_ERROR),
            ("(1]", SYNTAX_ERROR),
            ("f(a=1, 2)", SYNTAX_ERROR),
            ("f((a)=1)", SYNTAX_ERROR),
            ("a if b", SYNTAX_ERROR),
            ("a.1", SYNTAX_ERROR),
            ("1 <> 2", SYNTAX_ERROR),
            ("class", SYNTAX_ERROR),
        ] {
            assert_eq!(parsed(source), tree, "{source}");
        }
    }

    #[test]
    fn a_construct_outside_the_subset_is_named() {
        for (source, message) in [
            ("~1", "unsupported expression element: UnaryOp"),
            ("1 | 2", "unsupported expression element: BinOp"),
            ("1 << 2", "unsupported expression element: BinOp"),
            ("a @ b", "unsupported expression element: BinOp"),
            ("a[0]", "unsupported expression element: Subscript"),
            ("[*a]", "unsupported expression element: Starred"),
            ("f(*a)", "unsupported expression element: Starred"),
            ("f(**a)", "keyword unpacking is not supported"),
            ("lambda: 1", "unsupported expression element: Lambda"),
            ("{1: 2}", "unsupported expression element: Dict or Set"),
            ("(a := 1)", "unsupported expression element: NamedExpr"),
            ("[a for a in b]", "unsupported expression element: ListComp"),
            ("f(a for a in b)", "unsupported expression element: GeneratorExp"),
            ("await a", "unsupported expression element: Await"),
            ("(yield)", "unsupported expression element: Yield"),
            ("f'{a}'", "unsupported expression element: JoinedStr"),
            ("'a' f'b'", "unsupported expression element: JoinedStr"),
            ("a in b", "unsupported comparison: In"),
            ("a not in b", "unsupported comparison: NotIn"),
            ("a is b", "unsupported comparison: Is"),
            ("a is not b", "unsupported comparison: IsNot"),
            ("...", "unsupported constant: Ellipsis"),
            ("1.5j", "unsupported constant: 1.5j"),
            ("rb'a'", "unsupported constant: bytes literal"),
            ("'\\N{BULLET}'", "a \\N{...} character name escape is not supported"),
            ("'\\ud800'", "a string holding the surrogate U+D800 is not supported"),
            // Also where Python would not evaluate it.
            ("True or a[0]", "unsupported expression element: Subscript"),
        ] {
            assert_eq!(parsed(source), format!("ValueError: {message}"), "{source}");
        }
    }

    #[test]
    fn nesting_is_refused_where_python_refuses_it() {
        // Two hundred open brackets take more stack than a test thread has in an unoptimized build.
        let checks = || {
            let overflow = Err("MemoryError: Parser stack overflowed - Python source too complex to parse".to_string());
            let syntax_error = Err(SYNTAX_ERROR.to_string());
            // The depth of the tree of a nested expression, or its error.
            let nested = |open: &str, count: usize, leaf: &str, close: &str| {
                parse_expression(&format!("{}{leaf}{}", open.repeat(count), close.repeat(count)))
                    .map(|tree| tree.depth)
                    .map_err(|error| format!("{}: {}", error.class, error.message))
            };
            // Python reaches rule 26 for a number and one rule more for each sign.
            assert_eq!(nested("-", 5974, "1", ""), Ok(5975));
            assert_eq!(nested("-", 5975, "1", ""), overflow);
            assert_eq!(nested("not ", 5975, "x", ""), Ok(5976));
            assert_eq!(nested("not ", 5976, "x", ""), overflow);
            assert_eq!(nested("2 ** ", 2987, "1", ""), Ok(2988));
            assert_eq!(nested("2 ** ", 2988, "1", ""), overflow);
            assert_eq!(nested("1 if 1 else ", 5974, "1", ""), Ok(5975));
            assert_eq!(nested("1 if 1 else ", 5975, "1", ""), overflow);
            // An empty call reaches 25 rules more than its name.
            assert_eq!(nested("-", 5950, "f()", ""), Ok(5952));
            assert_eq!(nested("-", 5951, "f()", ""), overflow);
            assert_eq!(nested("(", MAX_BRACKETS, "1", ")"), Ok(1));
            assert_eq!(nested("(", MAX_BRACKETS + 1, "1", ")"), syntax_error);
            assert_eq!(nested("[", MAX_BRACKETS, "", "]"), Ok(200));
            assert_eq!(nested("[", MAX_BRACKETS + 1, "", "]"), syntax_error);
            assert_eq!(nested("f(", MAX_BRACKETS, "1", ")"), Ok(201));
            // A chain of operators nests no rules, only the tree.
            assert_eq!(nested("", 0, &format!("1{}", " + 1".repeat(20000)), ""), Ok(20001));
        };
        let thread = std::thread::Builder::new().stack_size(1 << 24).spawn(checks);
        thread.expect("thread").join().expect("checks");
    }
}
