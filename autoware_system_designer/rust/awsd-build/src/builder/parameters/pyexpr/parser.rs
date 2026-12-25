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

//! Parser of a Python expression: `ast.parse(source, mode="eval")` of Python 3.12.
//!
//! The rules are those of the PEG grammar of CPython, tried in the same order with the same memoized rules,
//! in two passes: the first without the `invalid_` rules, the second, after a failure, with them. Which text
//! is an expression, the tree it has, and the message and line of a syntax error all follow from that order.

use std::collections::HashMap;
use std::rc::Rc;

use super::ast::{BinOperator, BoolOperator, CmpOperator, Constant, Expr, ExprKind, ExprRef, Keyword, UnaryOperator};
use super::bigint::BigInt;
use super::strings::{self, StringError};
use super::tokenizer::{Done, Token, TokenKind, Tokenizer};
use super::unicode;
use super::PyException;

/// Depth of rules at which CPython gives up on a source text.
const MAXSTACK: usize = 6000;
/// Decimal digits of an integer literal CPython converts (`sys.get_int_max_str_digits()`).
pub(crate) const MAX_STR_DIGITS: usize = 4300;

const KEYWORDS: [&str; 33] = [
    "False", "None", "True", "and", "as", "assert", "break", "class", "continue", "def", "del", "elif", "else",
    "except", "finally", "for", "from", "global", "if", "import", "in", "is", "lambda", "nonlocal", "not", "or",
    "pass", "raise", "return", "try", "while", "with", "yield",
];
const SOFT_KEYWORDS: [&str; 4] = ["_", "case", "match", "type"];

/// Marker of a raised error: the error itself is in `Parser::error`.
#[derive(Debug)]
struct Raised;

type PResult<T> = Result<Option<T>, Raised>;

/// The value of an expression or the end of the alternative being tried.
macro_rules! m {
    ($e:expr) => {
        match $e? {
            Some(value) => value,
            None => return Ok(None),
        }
    };
}

/// Tries one alternative of a rule; the rule ends with its value when it matches.
macro_rules! alt {
    ($p:ident, $body:expr) => {{
        let mark = $p.mark;
        let attempt: PResult<_> = $body;
        match attempt? {
            Some(value) => return Ok(Some(value)),
            None => $p.mark = mark,
        }
    }};
}

/// Tries one alternative of an `invalid_` rule: once its pattern matches, the rule ends, with an error raised
/// or with no match.
macro_rules! inv {
    ($p:ident, $body:expr) => {{
        let mark = $p.mark;
        let attempt: PResult<()> = $body;
        match attempt? {
            Some(()) => return Ok(None),
            None => $p.mark = mark,
        }
    }};
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Rule {
    Expression,
    StarExpression,
    Disjunction,
    Conjunction,
    Inversion,
    BitwiseOr,
    BitwiseXor,
    BitwiseAnd,
    ShiftExpr,
    Sum,
    Term,
    Factor,
    AwaitPrimary,
    Primary,
    Strings,
    Arguments,
    StarTarget,
    TargetWithStarAtom,
    TPrimary,
    InvalidNamedExpression,
}

/// Arguments of a call as the `args` rule collects them.
#[derive(Clone)]
struct CallArgs {
    args: Vec<ExprRef>,
    keywords: Rc<Vec<Keyword>>,
}

#[derive(Clone)]
enum Memo {
    Expr(Option<ExprRef>),
    Args(Option<CallArgs>),
}

/// An argument of the keyword part of a call: a keyword, or a starred expression among the keywords.
enum KeywordOrStarred {
    Keyword(Keyword),
    Starred(ExprRef),
}

/// One `for ... in ... if ...` clause.
struct Comprehension;

/// Reader of one expression: the tokens read so far, the position among them, and the memo of the rules.
pub(super) struct Parser {
    tok: Tokenizer,
    tokens: Vec<Token>,
    mark: usize,
    level: usize,
    call_invalid_rules: bool,
    memo: HashMap<(usize, Rule), (Memo, usize)>,
    error: Option<PyException>,
}

fn node(kind: ExprKind, lineno: u32, col_offset: i64) -> ExprRef {
    Rc::new(Expr::new(kind, lineno, col_offset))
}

fn like(kind: ExprKind, start: &ExprRef) -> ExprRef {
    node(kind, start.lineno, start.col_offset)
}

/// Parses *source* as `ast.parse(source, mode="eval")` does and returns the body of the tree.
pub(crate) fn parse_expression(source: &str) -> Result<ExprRef, PyException> {
    if source.contains('\0') {
        return Err(PyException::new(
            "SyntaxError",
            "source code string cannot contain null bytes",
        ));
    }
    let mut parser = Parser {
        tok: Tokenizer::new(source),
        tokens: Vec::new(),
        mark: 0,
        level: 0,
        call_invalid_rules: false,
        memo: HashMap::new(),
        error: None,
    };
    parser.run()
}

impl Parser {
    // ---------------------------------------------------------------------------------------------------------
    // Errors

    fn raise(&mut self, class: &'static str, message: String) -> Raised {
        if self.error.is_none() {
            self.error = Some(PyException::new(class, message));
        }
        Raised
    }

    fn raise_at(&mut self, class: &'static str, message: impl AsRef<str>, lineno: u32) -> Raised {
        self.raise(class, format!("{} (<unknown>, line {lineno})", message.as_ref()))
    }

    /// A syntax error at the last token read.
    fn raise_syntax(&mut self, message: impl AsRef<str>) -> Raised {
        let lineno = self.tokens.last().map_or(0, |token| token.lineno);
        self.raise_at("SyntaxError", message, lineno)
    }

    fn raise_indentation(&mut self, message: &str) -> Raised {
        let lineno = self.tokens.last().map_or(0, |token| token.lineno);
        self.raise_at("IndentationError", message, lineno)
    }

    /// A syntax error at the token the parser stands on.
    fn raise_on_next_token(&mut self, message: &str) -> Raised {
        if self.error.is_some() {
            return Raised;
        }
        if self.mark == self.tokens.len() && self.fill_token().is_err() {
            return Raised;
        }
        let lineno = self.tokens[self.mark].lineno;
        self.raise_at("SyntaxError", message, lineno)
    }

    fn raise_unclosed_parentheses(&mut self) -> Raised {
        match self.tok.innermost_open() {
            Some((open, lineno)) => self.raise_at("SyntaxError", format!("'{open}' was never closed"), lineno),
            None => self.raise_syntax("unexpected EOF while parsing"),
        }
    }

    /// The error of an error token.
    fn tokenizer_error(&mut self) -> Raised {
        if let Some(error) = self.tok.error.clone() {
            return self.raise_at("SyntaxError", error.message, error.lineno);
        }
        let lineno = self.tok.lineno;
        match self.tok.done {
            Done::Eof => {
                if self.tok.level() > 0 {
                    self.raise_unclosed_parentheses()
                } else {
                    self.raise_syntax("unexpected EOF while parsing")
                }
            }
            Done::Dedent => self.raise_indentation("unindent does not match any outer indentation level"),
            Done::TabSpace => self.raise_at("TabError", "inconsistent use of tabs and spaces in indentation", lineno),
            Done::TooDeep => self.raise_at("IndentationError", "too many levels of indentation", lineno),
            Done::LineCont => self.raise_at(
                "SyntaxError",
                "unexpected character after line continuation character",
                lineno,
            ),
            _ => self.raise_at("SyntaxError", "unknown parsing error", lineno),
        }
    }

    // ---------------------------------------------------------------------------------------------------------
    // Tokens

    fn fill_token(&mut self) -> Result<(), Raised> {
        let mut token = self.tok.get();
        if token.kind == TokenKind::Name && KEYWORDS.contains(&token.text.as_str()) {
            token.kind = TokenKind::Keyword;
        }
        let is_error = token.kind == TokenKind::ErrorToken;
        self.tokens.push(token);
        if is_error {
            return Err(self.tokenizer_error());
        }
        Ok(())
    }

    fn ensure(&mut self) -> Result<(), Raised> {
        if self.mark == self.tokens.len() {
            self.fill_token()?;
        }
        Ok(())
    }

    /// The operator or reserved word *text*.
    fn tok(&mut self, text: &str) -> PResult<usize> {
        self.ensure()?;
        let token = &self.tokens[self.mark];
        if matches!(token.kind, TokenKind::Op | TokenKind::Keyword) && token.text == text {
            self.mark += 1;
            return Ok(Some(self.mark - 1));
        }
        Ok(None)
    }

    fn kind(&mut self, kind: TokenKind) -> PResult<usize> {
        self.ensure()?;
        if self.tokens[self.mark].kind == kind {
            self.mark += 1;
            return Ok(Some(self.mark - 1));
        }
        Ok(None)
    }

    fn line(&self, token: usize) -> u32 {
        self.tokens[token].lineno
    }

    fn name_token(&mut self) -> PResult<ExprRef> {
        let index = m!(self.kind(TokenKind::Name));
        let token = &self.tokens[index];
        let name = unicode::normalize_identifier(&token.text);
        Ok(Some(node(ExprKind::Name(name), token.lineno, token.col_offset)))
    }

    fn soft_keyword(&mut self) -> PResult<ExprRef> {
        self.ensure()?;
        let token = &self.tokens[self.mark];
        // The text is compared up to its own length: a name that starts a soft keyword counts as one.
        let starts_keyword = SOFT_KEYWORDS
            .iter()
            .any(|keyword| keyword.starts_with(token.text.as_str()));
        if token.kind != TokenKind::Name || !starts_keyword {
            return Ok(None);
        }
        self.name_token()
    }

    fn number_token(&mut self) -> PResult<ExprRef> {
        let index = m!(self.kind(TokenKind::Number));
        let (lineno, col_offset) = (self.tokens[index].lineno, self.tokens[index].col_offset);
        let text: String = self.tokens[index].text.chars().filter(|c| *c != '_').collect();
        match parse_number(&text) {
            Ok(constant) => Ok(Some(node(ExprKind::Constant(constant), lineno, col_offset))),
            Err(message) => Err(self.raise_at(
                "SyntaxError",
                format!(
                    "{message} - Consider hexadecimal for huge integer literals to avoid decimal conversion limits."
                ),
                lineno,
            )),
        }
    }

    /// Whether *f* matches here; nothing is read either way.
    fn look<T>(&mut self, f: impl FnOnce(&mut Self) -> PResult<T>) -> Result<bool, Raised> {
        let mark = self.mark;
        let result = f(self)?;
        self.mark = mark;
        Ok(result.is_some())
    }

    fn look_tok(&mut self, text: &str) -> Result<bool, Raised> {
        self.look(|p| p.tok(text))
    }

    // ---------------------------------------------------------------------------------------------------------
    // Rule machinery

    fn enter(&mut self) -> Result<(), Raised> {
        if self.level >= MAXSTACK {
            return Err(self.raise(
                "MemoryError",
                "Parser stack overflowed - Python source too complex to parse".to_string(),
            ));
        }
        self.level += 1;
        Ok(())
    }

    /// Runs a rule one level deeper.
    fn rule<T>(&mut self, body: impl FnOnce(&mut Self) -> PResult<T>) -> PResult<T> {
        self.enter()?;
        let result = body(self);
        self.level -= 1;
        result
    }

    /// A group of the grammar: where it does not match, nothing is read.
    fn group<T>(&mut self, body: impl FnOnce(&mut Self) -> PResult<T>) -> PResult<T> {
        self.enter()?;
        let mark = self.mark;
        let result = body(self);
        self.level -= 1;
        if let Ok(None) = result {
            self.mark = mark;
        }
        result
    }

    fn loop0<T>(&mut self, mut element: impl FnMut(&mut Self) -> PResult<T>) -> Result<Vec<T>, Raised> {
        self.enter()?;
        let mut items = Vec::new();
        loop {
            let mark = self.mark;
            match element(self) {
                Ok(Some(item)) => items.push(item),
                Ok(None) => {
                    self.mark = mark;
                    break;
                }
                Err(raised) => {
                    self.level -= 1;
                    return Err(raised);
                }
            }
        }
        self.level -= 1;
        Ok(items)
    }

    fn loop1<T>(&mut self, element: impl FnMut(&mut Self) -> PResult<T>) -> PResult<Vec<T>> {
        let items = self.loop0(element)?;
        Ok(if items.is_empty() { None } else { Some(items) })
    }

    /// One or more *element*, separated by the operator *separator*.
    fn gather<T>(&mut self, separator: &str, mut element: impl FnMut(&mut Self) -> PResult<T>) -> PResult<Vec<T>> {
        self.enter()?;
        let mark = self.mark;
        let result = (|| {
            let first = m!(element(self));
            let mut items = vec![first];
            let rest = self.loop0(|p| {
                m!(p.tok(separator));
                element(p)
            })?;
            items.extend(rest);
            Ok(Some(items))
        })();
        self.level -= 1;
        if let Ok(None) = result {
            self.mark = mark;
        }
        result
    }

    fn memoized(&mut self, rule: Rule, body: fn(&mut Self) -> PResult<ExprRef>) -> PResult<ExprRef> {
        self.enter()?;
        let result = (|| {
            self.ensure()?;
            if let Some((Memo::Expr(value), end)) = self.memo.get(&(self.mark, rule)) {
                let (value, end) = (value.clone(), *end);
                self.mark = end;
                return Ok(value);
            }
            let start = self.mark;
            let value = body(self)?;
            if value.is_none() {
                self.mark = start;
            }
            self.memo.insert((start, rule), (Memo::Expr(value.clone()), self.mark));
            Ok(value)
        })();
        self.level -= 1;
        result
    }

    /// A rule that refers to itself at its start: the match is grown from the shortest one.
    fn left_recursive(&mut self, rule: Rule, raw: fn(&mut Self) -> PResult<ExprRef>) -> PResult<ExprRef> {
        self.enter()?;
        let result = (|| {
            self.ensure()?;
            if let Some((Memo::Expr(value), end)) = self.memo.get(&(self.mark, rule)) {
                let (value, end) = (value.clone(), *end);
                self.mark = end;
                return Ok(value);
            }
            let mark = self.mark;
            let mut resmark = self.mark;
            let mut result: Option<ExprRef> = None;
            loop {
                self.memo.insert((mark, rule), (Memo::Expr(result.clone()), self.mark));
                self.mark = mark;
                let raw_result = self.rule(raw)?;
                match raw_result {
                    Some(value) if self.mark > resmark => {
                        resmark = self.mark;
                        result = Some(value);
                    }
                    _ => break,
                }
            }
            self.mark = resmark;
            Ok(result)
        })();
        self.level -= 1;
        result
    }

    // ---------------------------------------------------------------------------------------------------------
    // Driver

    fn run(&mut self) -> Result<ExprRef, PyException> {
        if let Ok(Some(tree)) = self.eval() {
            return Ok(tree);
        }
        if let Some(error) = &self.error {
            if !matches!(error.class, "SyntaxError" | "IndentationError" | "TabError") {
                return Err(error.clone());
            }
        }
        let last_token = self.tokens.len().saturating_sub(1);
        if self.error.is_none() {
            // The second pass, with the rules that only explain a failure.
            self.memo.clear();
            self.mark = 0;
            self.level = 0;
            self.call_invalid_rules = true;
            let _ = self.eval();
        }
        self.set_syntax_error(last_token);
        Err(self
            .error
            .clone()
            .unwrap_or_else(|| PyException::new("SyntaxError", "invalid syntax")))
    }

    fn set_syntax_error(&mut self, last_token: usize) {
        if let Some(error) = &self.error {
            let tokenizer_ok = self.tok.done == Done::Ok;
            if tokenizer_ok && matches!(error.class, "SyntaxError" | "IndentationError" | "TabError") {
                self.tokenize_full_source_to_check_for_errors();
            }
            return;
        }
        if self.tokens.is_empty() {
            self.raise_at("SyntaxError", "error at start before reading any input", 0);
            return;
        }
        let kind = self.tokens[last_token].kind;
        if kind == TokenKind::ErrorToken && self.tok.done == Done::Eof {
            if self.tok.level() > 0 {
                self.raise_unclosed_parentheses();
            } else {
                self.raise_syntax("unexpected EOF while parsing");
            }
            return;
        }
        if kind == TokenKind::Indent || kind == TokenKind::Dedent {
            let message = if kind == TokenKind::Indent {
                "unexpected indent"
            } else {
                "unexpected unindent"
            };
            self.raise_indentation(message);
            return;
        }
        let lineno = self.tokens[last_token].lineno;
        self.raise_at("SyntaxError", "invalid syntax", lineno);
        self.tokenize_full_source_to_check_for_errors();
    }

    /// Reads the rest of the text: an error of the tokenizer there replaces the error of the parser.
    fn tokenize_full_source_to_check_for_errors(&mut self) {
        let current_err_line = self.tokens.last().map_or(0, |token| token.lineno);
        let mut replacement: Option<PyException> = None;
        loop {
            let token = self.tok.get();
            match token.kind {
                TokenKind::ErrorToken => {
                    if let Some(error) = self.tok.error.clone() {
                        replacement = Some(PyException::new(
                            "SyntaxError",
                            format!("{} (<unknown>, line {})", error.message, error.lineno),
                        ));
                    } else if let Some((open, lineno)) = self.tok.innermost_open() {
                        if current_err_line > lineno {
                            replacement = Some(PyException::new(
                                "SyntaxError",
                                format!("'{open}' was never closed (<unknown>, line {lineno})"),
                            ));
                        }
                    }
                    break;
                }
                TokenKind::EndMarker => break,
                _ => continue,
            }
        }
        if let Some(error) = replacement {
            if !self.tok.inside_fstring() {
                self.error = Some(error);
            }
        }
    }

    // ---------------------------------------------------------------------------------------------------------
    // Rules, in the order of the grammar

    /// eval: expressions NEWLINE* ENDMARKER
    fn eval(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            let a = m!(p.expressions());
            p.loop0(|p| p.kind(TokenKind::Newline))?;
            m!(p.kind(TokenKind::EndMarker));
            Ok(Some(a))
        })
    }

    fn expressions(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            alt!(p, {
                (|| {
                    let a = m!(p.expression());
                    let b = m!(p.loop1(|p| {
                        p.group(|p| {
                            m!(p.tok(","));
                            p.expression()
                        })
                    }));
                    p.tok(",")?;
                    let mut elts = vec![a.clone()];
                    elts.extend(b);
                    Ok(Some(like(ExprKind::Tuple(elts), &a)))
                })()
            });
            alt!(p, {
                (|| {
                    let a = m!(p.expression());
                    m!(p.tok(","));
                    Ok(Some(like(ExprKind::Tuple(vec![a.clone()]), &a)))
                })()
            });
            p.expression()
        })
    }

    fn expression(&mut self) -> PResult<ExprRef> {
        self.memoized(Rule::Expression, |p| {
            if p.call_invalid_rules {
                alt!(p, p.invalid_expression());
                alt!(p, p.invalid_legacy_expression());
            }
            alt!(p, p.if_expression());
            alt!(p, p.disjunction());
            p.lambdef()
        })
    }

    /// disjunction 'if' disjunction 'else' expression
    fn if_expression(&mut self) -> PResult<ExprRef> {
        let a = m!(self.disjunction());
        m!(self.tok("if"));
        let b = m!(self.disjunction());
        m!(self.tok("else"));
        let c = m!(self.expression());
        Ok(Some(like(
            ExprKind::IfExp {
                test: b,
                body: a.clone(),
                orelse: c,
            },
            &a,
        )))
    }

    fn yield_expr(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            alt!(p, {
                (|| {
                    let start = m!(p.tok("yield"));
                    m!(p.tok("from"));
                    m!(p.expression());
                    Ok(Some(node(
                        ExprKind::YieldFrom,
                        p.line(start),
                        p.tokens[start].col_offset,
                    )))
                })()
            });
            let start = m!(p.tok("yield"));
            p.star_expressions()?;
            Ok(Some(node(ExprKind::Yield, p.line(start), p.tokens[start].col_offset)))
        })
    }

    fn star_expressions(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            alt!(p, {
                (|| {
                    let a = m!(p.star_expression());
                    let b = m!(p.loop1(|p| {
                        p.group(|p| {
                            m!(p.tok(","));
                            p.star_expression()
                        })
                    }));
                    p.tok(",")?;
                    let mut elts = vec![a.clone()];
                    elts.extend(b);
                    Ok(Some(like(ExprKind::Tuple(elts), &a)))
                })()
            });
            alt!(p, {
                (|| {
                    let a = m!(p.star_expression());
                    m!(p.tok(","));
                    Ok(Some(like(ExprKind::Tuple(vec![a.clone()]), &a)))
                })()
            });
            p.star_expression()
        })
    }

    fn star_expression(&mut self) -> PResult<ExprRef> {
        self.memoized(Rule::StarExpression, |p| {
            alt!(p, p.starred_bitwise_or());
            p.expression()
        })
    }

    /// '*' bitwise_or
    fn starred_bitwise_or(&mut self) -> PResult<ExprRef> {
        let star = m!(self.tok("*"));
        let a = m!(self.bitwise_or());
        Ok(Some(node(
            ExprKind::Starred(a),
            self.line(star),
            self.tokens[star].col_offset,
        )))
    }

    fn star_named_expressions(&mut self) -> PResult<Vec<ExprRef>> {
        self.rule(|p| {
            let a = m!(p.gather(",", |p| p.star_named_expression()));
            p.tok(",")?;
            Ok(Some(a))
        })
    }

    fn star_named_expression(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            alt!(p, p.starred_bitwise_or());
            p.named_expression()
        })
    }

    fn assignment_expression(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            let mark = p.mark;
            let a = m!(p.name_token());
            if p.tok(":=")?.is_none() {
                p.mark = mark;
                return Ok(None);
            }
            match p.expression()? {
                Some(_) => Ok(Some(like(ExprKind::NamedExpr, &a))),
                None => {
                    p.mark = mark;
                    Ok(None)
                }
            }
        })
    }

    fn named_expression(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            alt!(p, p.assignment_expression());
            if p.call_invalid_rules {
                alt!(p, p.invalid_named_expression());
            }
            let a = m!(p.expression());
            if p.look_tok(":=")? {
                return Ok(None);
            }
            Ok(Some(a))
        })
    }

    fn disjunction(&mut self) -> PResult<ExprRef> {
        self.memoized(Rule::Disjunction, |p| {
            alt!(p, {
                (|| {
                    let a = m!(p.conjunction());
                    let b = m!(p.loop1(|p| {
                        p.group(|p| {
                            m!(p.tok("or"));
                            p.conjunction()
                        })
                    }));
                    let mut values = vec![a.clone()];
                    values.extend(b);
                    Ok(Some(like(
                        ExprKind::BoolOp {
                            op: BoolOperator::Or,
                            values,
                        },
                        &a,
                    )))
                })()
            });
            p.conjunction()
        })
    }

    fn conjunction(&mut self) -> PResult<ExprRef> {
        self.memoized(Rule::Conjunction, |p| {
            alt!(p, {
                (|| {
                    let a = m!(p.inversion());
                    let b = m!(p.loop1(|p| {
                        p.group(|p| {
                            m!(p.tok("and"));
                            p.inversion()
                        })
                    }));
                    let mut values = vec![a.clone()];
                    values.extend(b);
                    Ok(Some(like(
                        ExprKind::BoolOp {
                            op: BoolOperator::And,
                            values,
                        },
                        &a,
                    )))
                })()
            });
            p.inversion()
        })
    }

    fn inversion(&mut self) -> PResult<ExprRef> {
        self.memoized(Rule::Inversion, |p| {
            alt!(p, {
                (|| {
                    let not = m!(p.tok("not"));
                    let a = m!(p.inversion());
                    Ok(Some(node(
                        ExprKind::UnaryOp {
                            op: UnaryOperator::Not,
                            operand: a,
                        },
                        p.line(not),
                        p.tokens[not].col_offset,
                    )))
                })()
            });
            p.comparison()
        })
    }

    fn comparison(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            alt!(p, {
                (|| {
                    let a = m!(p.bitwise_or());
                    let pairs = m!(p.loop1(|p| p.compare_op_bitwise_or_pair()));
                    let (ops, comparators) = pairs.into_iter().unzip();
                    Ok(Some(like(
                        ExprKind::Compare {
                            left: a.clone(),
                            ops,
                            comparators,
                        },
                        &a,
                    )))
                })()
            });
            p.bitwise_or()
        })
    }

    fn compare_op_bitwise_or_pair(&mut self) -> PResult<(CmpOperator, ExprRef)> {
        self.rule(|p| {
            let simple: [(&str, CmpOperator); 2] = [("==", CmpOperator::Eq), ("!=", CmpOperator::NotEq)];
            for (text, op) in simple {
                alt!(p, p.rule(|p| p.compare_pair(&[text], op)));
            }
            let rest: [(&[&str], CmpOperator); 8] = [
                (&["<="], CmpOperator::LtE),
                (&["<"], CmpOperator::Lt),
                (&[">="], CmpOperator::GtE),
                (&[">"], CmpOperator::Gt),
                (&["not", "in"], CmpOperator::NotIn),
                (&["in"], CmpOperator::In),
                (&["is", "not"], CmpOperator::IsNot),
                (&["is"], CmpOperator::Is),
            ];
            for (texts, op) in rest {
                alt!(p, p.rule(|p| p.compare_pair(texts, op)));
            }
            Ok(None)
        })
    }

    fn compare_pair(&mut self, texts: &[&str], op: CmpOperator) -> PResult<(CmpOperator, ExprRef)> {
        let mark = self.mark;
        for text in texts {
            if self.tok(text)?.is_none() {
                self.mark = mark;
                return Ok(None);
            }
        }
        match self.bitwise_or()? {
            Some(a) => Ok(Some((op, a))),
            None => {
                self.mark = mark;
                Ok(None)
            }
        }
    }

    /// One alternative `left operator right` of a rule that grows to the left.
    fn binary(
        &mut self,
        left: fn(&mut Self) -> PResult<ExprRef>,
        text: &str,
        op: BinOperator,
        right: fn(&mut Self) -> PResult<ExprRef>,
    ) -> PResult<ExprRef> {
        let a = m!(left(self));
        m!(self.tok(text));
        let b = m!(right(self));
        Ok(Some(like(
            ExprKind::BinOp {
                left: a.clone(),
                op,
                right: b,
            },
            &a,
        )))
    }

    fn bitwise_or(&mut self) -> PResult<ExprRef> {
        self.left_recursive(Rule::BitwiseOr, |p| {
            alt!(
                p,
                p.binary(Self::bitwise_or, "|", BinOperator::BitOr, Self::bitwise_xor)
            );
            p.bitwise_xor()
        })
    }

    fn bitwise_xor(&mut self) -> PResult<ExprRef> {
        self.left_recursive(Rule::BitwiseXor, |p| {
            alt!(
                p,
                p.binary(Self::bitwise_xor, "^", BinOperator::BitXor, Self::bitwise_and)
            );
            p.bitwise_and()
        })
    }

    fn bitwise_and(&mut self) -> PResult<ExprRef> {
        self.left_recursive(Rule::BitwiseAnd, |p| {
            alt!(
                p,
                p.binary(Self::bitwise_and, "&", BinOperator::BitAnd, Self::shift_expr)
            );
            p.shift_expr()
        })
    }

    fn shift_expr(&mut self) -> PResult<ExprRef> {
        self.left_recursive(Rule::ShiftExpr, |p| {
            alt!(p, p.binary(Self::shift_expr, "<<", BinOperator::LShift, Self::sum));
            alt!(p, p.binary(Self::shift_expr, ">>", BinOperator::RShift, Self::sum));
            p.sum()
        })
    }

    fn sum(&mut self) -> PResult<ExprRef> {
        self.left_recursive(Rule::Sum, |p| {
            alt!(p, p.binary(Self::sum, "+", BinOperator::Add, Self::term));
            alt!(p, p.binary(Self::sum, "-", BinOperator::Sub, Self::term));
            p.term()
        })
    }

    fn term(&mut self) -> PResult<ExprRef> {
        self.left_recursive(Rule::Term, |p| {
            alt!(p, p.binary(Self::term, "*", BinOperator::Mult, Self::factor));
            alt!(p, p.binary(Self::term, "/", BinOperator::Div, Self::factor));
            alt!(p, p.binary(Self::term, "//", BinOperator::FloorDiv, Self::factor));
            alt!(p, p.binary(Self::term, "%", BinOperator::Mod, Self::factor));
            alt!(p, p.binary(Self::term, "@", BinOperator::MatMult, Self::factor));
            p.factor()
        })
    }

    fn factor(&mut self) -> PResult<ExprRef> {
        self.memoized(Rule::Factor, |p| {
            let unary: [(&str, UnaryOperator); 3] = [
                ("+", UnaryOperator::UAdd),
                ("-", UnaryOperator::USub),
                ("~", UnaryOperator::Invert),
            ];
            for (text, op) in unary {
                alt!(p, {
                    (|| {
                        let sign = m!(p.tok(text));
                        let a = m!(p.factor());
                        Ok(Some(node(
                            ExprKind::UnaryOp { op, operand: a },
                            p.line(sign),
                            p.tokens[sign].col_offset,
                        )))
                    })()
                });
            }
            p.power()
        })
    }

    fn power(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            alt!(p, p.binary(Self::await_primary, "**", BinOperator::Pow, Self::factor));
            p.await_primary()
        })
    }

    fn await_primary(&mut self) -> PResult<ExprRef> {
        self.memoized(Rule::AwaitPrimary, |p| {
            alt!(p, {
                (|| {
                    let start = m!(p.kind(TokenKind::Await));
                    m!(p.primary());
                    Ok(Some(node(ExprKind::Await, p.line(start), p.tokens[start].col_offset)))
                })()
            });
            p.primary()
        })
    }

    fn primary(&mut self) -> PResult<ExprRef> {
        self.left_recursive(Rule::Primary, |p| {
            alt!(p, {
                (|| {
                    let a = m!(p.primary());
                    m!(p.tok("."));
                    let b = m!(p.name_token());
                    let attr = match &b.kind {
                        ExprKind::Name(name) => name.clone(),
                        _ => String::new(),
                    };
                    Ok(Some(like(ExprKind::Attribute { value: a.clone(), attr }, &a)))
                })()
            });
            alt!(p, {
                (|| {
                    let a = m!(p.primary());
                    let b = m!(p.genexp());
                    Ok(Some(like(
                        ExprKind::Call {
                            func: a.clone(),
                            args: vec![b],
                            keywords: Vec::new(),
                        },
                        &a,
                    )))
                })()
            });
            alt!(p, {
                (|| {
                    let a = m!(p.primary());
                    m!(p.tok("("));
                    let b = p.arguments()?;
                    m!(p.tok(")"));
                    Ok(Some(call_node(&a, b)))
                })()
            });
            alt!(p, {
                (|| {
                    let a = m!(p.primary());
                    m!(p.tok("["));
                    m!(p.slices());
                    m!(p.tok("]"));
                    Ok(Some(like(ExprKind::Subscript, &a)))
                })()
            });
            p.atom()
        })
    }

    fn slices(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            alt!(p, {
                (|| {
                    let a = m!(p.slice());
                    if p.look_tok(",")? {
                        return Ok(None);
                    }
                    Ok(Some(a))
                })()
            });
            let a = m!(p.gather(",", |p| {
                p.group(|p| {
                    alt!(p, p.slice());
                    p.starred_expression()
                })
            }));
            p.tok(",")?;
            let first = a[0].clone();
            Ok(Some(like(ExprKind::Tuple(a), &first)))
        })
    }

    fn slice(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            alt!(p, {
                (|| {
                    p.ensure()?;
                    let (lineno, col_offset) = (p.tokens[p.mark].lineno, p.tokens[p.mark].col_offset);
                    p.expression()?;
                    m!(p.tok(":"));
                    p.expression()?;
                    p.group(|p| {
                        m!(p.tok(":"));
                        p.expression()?;
                        Ok(Some(()))
                    })?;
                    Ok(Some(node(ExprKind::Slice, lineno, col_offset)))
                })()
            });
            p.named_expression()
        })
    }

    fn atom(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            alt!(p, p.name_token());
            let constants: [(&str, Constant); 3] = [
                ("True", Constant::Bool(true)),
                ("False", Constant::Bool(false)),
                ("None", Constant::None),
            ];
            for (text, constant) in constants {
                alt!(p, {
                    (|| {
                        let index = m!(p.tok(text));
                        Ok(Some(node(
                            ExprKind::Constant(constant),
                            p.line(index),
                            p.tokens[index].col_offset,
                        )))
                    })()
                });
            }
            alt!(p, {
                (|| {
                    let string_follows = p.look(|p| {
                        p.group(|p| {
                            alt!(p, p.kind(TokenKind::String));
                            p.kind(TokenKind::FStringStart)
                        })
                    })?;
                    if !string_follows {
                        return Ok(None);
                    }
                    p.strings()
                })()
            });
            alt!(p, p.number_token());
            alt!(p, {
                (|| {
                    if !p.look_tok("(")? {
                        return Ok(None);
                    }
                    p.group(|p| {
                        alt!(p, p.tuple());
                        alt!(p, p.group_rule());
                        p.genexp()
                    })
                })()
            });
            alt!(p, {
                (|| {
                    if !p.look_tok("[")? {
                        return Ok(None);
                    }
                    p.group(|p| {
                        alt!(p, p.list());
                        p.listcomp()
                    })
                })()
            });
            alt!(p, {
                (|| {
                    if !p.look_tok("{")? {
                        return Ok(None);
                    }
                    p.group(|p| {
                        alt!(p, p.dict());
                        alt!(p, p.set());
                        alt!(p, p.dictcomp());
                        p.setcomp()
                    })
                })()
            });
            let index = m!(p.tok("..."));
            Ok(Some(node(
                ExprKind::Constant(Constant::Ellipsis),
                p.line(index),
                p.tokens[index].col_offset,
            )))
        })
    }

    fn group_rule(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            alt!(p, {
                (|| {
                    m!(p.tok("("));
                    let a = m!(p.group(|p| {
                        alt!(p, p.yield_expr());
                        p.named_expression()
                    }));
                    m!(p.tok(")"));
                    Ok(Some(a))
                })()
            });
            if p.call_invalid_rules {
                alt!(p, p.invalid_group());
            }
            Ok(None)
        })
    }

    fn lambdef(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            let start = m!(p.tok("lambda"));
            p.lambda_params()?;
            m!(p.tok(":"));
            m!(p.expression());
            Ok(Some(node(ExprKind::Lambda, p.line(start), p.tokens[start].col_offset)))
        })
    }

    fn lambda_params(&mut self) -> PResult<()> {
        self.rule(|p| {
            if p.call_invalid_rules {
                alt!(p, p.invalid_lambda_parameters());
            }
            p.lambda_parameters()
        })
    }

    fn lambda_parameters(&mut self) -> PResult<()> {
        self.rule(|p| {
            alt!(p, {
                (|| {
                    m!(p.lambda_slash_no_default());
                    p.loop0(|p| p.lambda_param_no_default())?;
                    p.loop0(|p| p.lambda_param_with_default())?;
                    p.lambda_star_etc()?;
                    Ok(Some(()))
                })()
            });
            alt!(p, {
                (|| {
                    m!(p.lambda_slash_with_default());
                    p.loop0(|p| p.lambda_param_with_default())?;
                    p.lambda_star_etc()?;
                    Ok(Some(()))
                })()
            });
            alt!(p, {
                (|| {
                    m!(p.loop1(|p| p.lambda_param_no_default()));
                    p.loop0(|p| p.lambda_param_with_default())?;
                    p.lambda_star_etc()?;
                    Ok(Some(()))
                })()
            });
            alt!(p, {
                (|| {
                    m!(p.loop1(|p| p.lambda_param_with_default()));
                    p.lambda_star_etc()?;
                    Ok(Some(()))
                })()
            });
            p.lambda_star_etc()
        })
    }

    fn lambda_slash_no_default(&mut self) -> PResult<()> {
        self.rule(|p| {
            alt!(p, {
                (|| {
                    m!(p.loop1(|p| p.lambda_param_no_default()));
                    m!(p.tok("/"));
                    m!(p.tok(","));
                    Ok(Some(()))
                })()
            });
            m!(p.loop1(|p| p.lambda_param_no_default()));
            m!(p.tok("/"));
            if !p.look_tok(":")? {
                return Ok(None);
            }
            Ok(Some(()))
        })
    }

    fn lambda_slash_with_default(&mut self) -> PResult<()> {
        self.rule(|p| {
            alt!(p, {
                (|| {
                    p.loop0(|p| p.lambda_param_no_default())?;
                    m!(p.loop1(|p| p.lambda_param_with_default()));
                    m!(p.tok("/"));
                    m!(p.tok(","));
                    Ok(Some(()))
                })()
            });
            p.loop0(|p| p.lambda_param_no_default())?;
            m!(p.loop1(|p| p.lambda_param_with_default()));
            m!(p.tok("/"));
            if !p.look_tok(":")? {
                return Ok(None);
            }
            Ok(Some(()))
        })
    }

    fn lambda_star_etc(&mut self) -> PResult<()> {
        self.rule(|p| {
            if p.call_invalid_rules {
                alt!(p, p.invalid_lambda_star_etc());
            }
            alt!(p, {
                (|| {
                    m!(p.tok("*"));
                    m!(p.lambda_param_no_default());
                    p.loop0(|p| p.lambda_param_maybe_default())?;
                    p.lambda_kwds()?;
                    Ok(Some(()))
                })()
            });
            alt!(p, {
                (|| {
                    m!(p.tok("*"));
                    m!(p.tok(","));
                    m!(p.loop1(|p| p.lambda_param_maybe_default()));
                    p.lambda_kwds()?;
                    Ok(Some(()))
                })()
            });
            p.lambda_kwds()
        })
    }

    fn lambda_kwds(&mut self) -> PResult<()> {
        self.rule(|p| {
            if p.call_invalid_rules {
                alt!(p, p.invalid_lambda_kwds());
            }
            m!(p.tok("**"));
            m!(p.lambda_param_no_default());
            Ok(Some(()))
        })
    }

    fn lambda_param_no_default(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            alt!(p, {
                (|| {
                    let a = m!(p.lambda_param());
                    m!(p.tok(","));
                    Ok(Some(a))
                })()
            });
            let a = m!(p.lambda_param());
            if !p.look_tok(":")? {
                return Ok(None);
            }
            Ok(Some(a))
        })
    }

    fn lambda_param_with_default(&mut self) -> PResult<()> {
        self.rule(|p| {
            alt!(p, {
                (|| {
                    m!(p.lambda_param());
                    m!(p.default());
                    m!(p.tok(","));
                    Ok(Some(()))
                })()
            });
            m!(p.lambda_param());
            m!(p.default());
            if !p.look_tok(":")? {
                return Ok(None);
            }
            Ok(Some(()))
        })
    }

    fn lambda_param_maybe_default(&mut self) -> PResult<()> {
        self.rule(|p| {
            alt!(p, {
                (|| {
                    m!(p.lambda_param());
                    p.default()?;
                    m!(p.tok(","));
                    Ok(Some(()))
                })()
            });
            m!(p.lambda_param());
            p.default()?;
            if !p.look_tok(":")? {
                return Ok(None);
            }
            Ok(Some(()))
        })
    }

    fn lambda_param(&mut self) -> PResult<ExprRef> {
        self.rule(|p| p.name_token())
    }

    fn default(&mut self) -> PResult<()> {
        self.rule(|p| {
            alt!(p, {
                (|| {
                    m!(p.tok("="));
                    m!(p.expression());
                    Ok(Some(()))
                })()
            });
            if p.call_invalid_rules {
                alt!(p, p.invalid_default());
            }
            Ok(None)
        })
    }

    // Literals

    fn fstring_middle(&mut self) -> PResult<FStringPart> {
        self.rule(|p| {
            alt!(p, {
                (|| {
                    m!(p.fstring_replacement_field());
                    Ok(Some(FStringPart::Field))
                })()
            });
            let index = m!(p.kind(TokenKind::FStringMiddle));
            Ok(Some(FStringPart::Text(p.tokens[index].text.clone())))
        })
    }

    fn fstring_replacement_field(&mut self) -> PResult<()> {
        self.rule(|p| {
            alt!(p, {
                (|| {
                    m!(p.tok("{"));
                    m!(p.group(|p| {
                        alt!(p, p.yield_expr());
                        p.star_expressions()
                    }));
                    p.tok("=")?;
                    let conversion = p.fstring_conversion()?;
                    p.fstring_full_format_spec()?;
                    m!(p.tok("}"));
                    if let Some(conversion) = conversion {
                        if let ExprKind::Name(name) = &conversion.kind {
                            if name.chars().count() > 1 || !matches!(name.as_str(), "s" | "r" | "a") {
                                let message = format!(
                                    "f-string: invalid conversion character {}: expected 's', 'r', or 'a'",
                                    awsd_base::pyfmt::str_repr(name)
                                );
                                return Err(p.raise_at("SyntaxError", message, conversion.lineno));
                            }
                        }
                    }
                    Ok(Some(()))
                })()
            });
            if p.call_invalid_rules {
                alt!(p, p.invalid_replacement_field());
            }
            Ok(None)
        })
    }

    fn fstring_conversion(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            let mark = p.mark;
            let bang = m!(p.tok("!"));
            let Some(conv) = p.name_token()? else {
                p.mark = mark;
                return Ok(None);
            };
            let token = &p.tokens[bang];
            if token.lineno != conv.lineno || token.end_col_offset != conv.col_offset {
                let lineno = token.lineno;
                return Err(p.raise_at(
                    "SyntaxError",
                    "f-string: conversion type must come right after the exclamanation mark",
                    lineno,
                ));
            }
            Ok(Some(conv))
        })
    }

    fn fstring_full_format_spec(&mut self) -> PResult<()> {
        self.rule(|p| {
            m!(p.tok(":"));
            p.loop0(|p| p.fstring_format_spec())?;
            Ok(Some(()))
        })
    }

    fn fstring_format_spec(&mut self) -> PResult<()> {
        self.rule(|p| {
            alt!(p, {
                (|| {
                    let index = m!(p.kind(TokenKind::FStringMiddle));
                    let text = p.tokens[index].text.clone();
                    match strings::decode_string(false, &text) {
                        Ok(_) => Ok(Some(())),
                        Err(error) => Err(p.raise_decode_error(error, false)),
                    }
                })()
            });
            p.fstring_replacement_field()
        })
    }

    fn fstring(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            let start = m!(p.kind(TokenKind::FStringStart));
            let parts = p.loop0(|p| p.fstring_middle())?;
            m!(p.kind(TokenKind::FStringEnd));
            let is_raw = p.tokens[start].text.contains(['r', 'R']);
            for part in parts {
                if let FStringPart::Text(text) = part {
                    let raw = is_raw || !text.contains('\\');
                    if let Err(error) = strings::decode_string(raw, &text) {
                        return Err(p.raise_decode_error(error, true));
                    }
                }
            }
            Ok(Some(node(
                ExprKind::JoinedStr,
                p.line(start),
                p.tokens[start].col_offset,
            )))
        })
    }

    /// The error of a literal whose text cannot be decoded; *wrapped* where the parser reports it as a syntax
    /// error, bare where the error of the decoder leaves the parser as it is.
    fn raise_decode_error(&mut self, error: StringError, wrapped: bool) -> Raised {
        match error {
            StringError::Unicode(message) if wrapped => self.raise_syntax(format!("(unicode error) {message}")),
            StringError::Unicode(message) => self.raise("UnicodeDecodeError", message),
            StringError::Value(message) if wrapped => self.raise_syntax(format!("(value error) {message}")),
            StringError::Value(message) => self.raise("ValueError", message),
            StringError::Syntax(message) => self.raise_syntax(message),
            StringError::Unsupported(message) => self.raise("ValueError", message),
        }
    }

    fn string(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            let index = m!(p.kind(TokenKind::String));
            let (lineno, col_offset) = (p.tokens[index].lineno, p.tokens[index].col_offset);
            let text = p.tokens[index].text.clone();
            match strings::parse_string(&text) {
                Ok(constant) => Ok(Some(node(ExprKind::Constant(constant), lineno, col_offset))),
                Err(StringError::Syntax(message)) => Err(p.raise_at("SyntaxError", message, lineno)),
                Err(error) => Err(p.raise_decode_error(error, true)),
            }
        })
    }

    fn strings(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            p.ensure()?;
            if let Some((Memo::Expr(value), end)) = p.memo.get(&(p.mark, Rule::Strings)) {
                let (value, end) = (value.clone(), *end);
                p.mark = end;
                return Ok(value);
            }
            let start = p.mark;
            let parts = p.loop1(|p| {
                p.group(|p| {
                    alt!(p, p.fstring());
                    p.string()
                })
            })?;
            let value = match parts {
                None => None,
                Some(parts) => Some(p.concatenate_strings(parts)?),
            };
            if value.is_none() {
                p.mark = start;
            }
            p.memo
                .insert((start, Rule::Strings), (Memo::Expr(value.clone()), p.mark));
            Ok(value)
        })
    }

    fn concatenate_strings(&mut self, parts: Vec<ExprRef>) -> Result<ExprRef, Raised> {
        let first = parts[0].clone();
        let mut fstring_found = false;
        let mut unicode_found = false;
        let mut bytes_found = false;
        for part in &parts {
            match &part.kind {
                ExprKind::Constant(Constant::Bytes(_)) => bytes_found = true,
                ExprKind::Constant(_) => unicode_found = true,
                _ => fstring_found = true,
            }
        }
        if (unicode_found || fstring_found) && bytes_found {
            return Err(self.raise_syntax("cannot mix bytes and nonbytes literals"));
        }
        if bytes_found {
            let mut joined = Vec::new();
            for part in &parts {
                if let ExprKind::Constant(Constant::Bytes(bytes)) = &part.kind {
                    joined.extend_from_slice(bytes);
                }
            }
            return Ok(like(ExprKind::Constant(Constant::Bytes(joined)), &first));
        }
        if fstring_found {
            return Ok(like(ExprKind::JoinedStr, &first));
        }
        if parts.len() == 1 {
            return Ok(first);
        }
        let mut joined = String::new();
        for part in &parts {
            if let ExprKind::Constant(Constant::Str(text)) = &part.kind {
                joined.push_str(text);
            }
        }
        Ok(like(ExprKind::Constant(Constant::Str(joined)), &first))
    }

    fn list(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            let open = m!(p.tok("["));
            let a = p.star_named_expressions()?;
            m!(p.tok("]"));
            Ok(Some(node(
                ExprKind::List(a.unwrap_or_default()),
                p.line(open),
                p.tokens[open].col_offset,
            )))
        })
    }

    fn tuple(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            let open = m!(p.tok("("));
            let a = p.group(|p| {
                let y = m!(p.star_named_expression());
                m!(p.tok(","));
                let z = p.star_named_expressions()?;
                let mut elts = vec![y];
                elts.extend(z.unwrap_or_default());
                Ok(Some(elts))
            })?;
            m!(p.tok(")"));
            Ok(Some(node(
                ExprKind::Tuple(a.unwrap_or_default()),
                p.line(open),
                p.tokens[open].col_offset,
            )))
        })
    }

    fn set(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            let open = m!(p.tok("{"));
            m!(p.star_named_expressions());
            m!(p.tok("}"));
            Ok(Some(node(ExprKind::Set, p.line(open), p.tokens[open].col_offset)))
        })
    }

    fn dict(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            alt!(p, {
                (|| {
                    let open = m!(p.tok("{"));
                    p.double_starred_kvpairs()?;
                    m!(p.tok("}"));
                    Ok(Some(node(ExprKind::Dict, p.line(open), p.tokens[open].col_offset)))
                })()
            });
            // The rule of the errors stands inside an alternative: it is tried on every pass.
            alt!(p, {
                (|| {
                    let open = m!(p.tok("{"));
                    m!(p.invalid_double_starred_kvpairs());
                    m!(p.tok("}"));
                    Ok(Some(node(ExprKind::Dict, p.line(open), p.tokens[open].col_offset)))
                })()
            });
            Ok(None)
        })
    }

    fn double_starred_kvpairs(&mut self) -> PResult<()> {
        self.rule(|p| {
            m!(p.gather(",", |p| p.double_starred_kvpair()));
            p.tok(",")?;
            Ok(Some(()))
        })
    }

    fn double_starred_kvpair(&mut self) -> PResult<()> {
        self.rule(|p| {
            alt!(p, {
                (|| {
                    m!(p.tok("**"));
                    m!(p.bitwise_or());
                    Ok(Some(()))
                })()
            });
            m!(p.kvpair());
            Ok(Some(()))
        })
    }

    fn kvpair(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            let a = m!(p.expression());
            m!(p.tok(":"));
            m!(p.expression());
            Ok(Some(a))
        })
    }

    // Comprehensions and generators

    fn for_if_clauses(&mut self) -> PResult<Vec<Comprehension>> {
        self.rule(|p| p.loop1(|p| p.for_if_clause()))
    }

    fn for_if_clause(&mut self) -> PResult<Comprehension> {
        self.rule(|p| {
            for is_async in [true, false] {
                let mark = p.mark;
                let mut cut = false;
                let attempt: PResult<Comprehension> = (|| {
                    if is_async {
                        m!(p.kind(TokenKind::Async));
                    }
                    m!(p.tok("for"));
                    m!(p.star_targets());
                    m!(p.tok("in"));
                    cut = true;
                    m!(p.disjunction());
                    p.loop0(|p| {
                        p.group(|p| {
                            m!(p.tok("if"));
                            p.disjunction()
                        })
                    })?;
                    Ok(Some(Comprehension))
                })();
                match attempt? {
                    Some(value) => return Ok(Some(value)),
                    None => {
                        p.mark = mark;
                        if cut {
                            return Ok(None);
                        }
                    }
                }
            }
            if p.call_invalid_rules {
                alt!(p, p.invalid_for_target());
            }
            Ok(None)
        })
    }

    fn listcomp(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            alt!(p, {
                (|| {
                    let open = m!(p.tok("["));
                    m!(p.named_expression());
                    m!(p.for_if_clauses());
                    m!(p.tok("]"));
                    Ok(Some(node(ExprKind::ListComp, p.line(open), p.tokens[open].col_offset)))
                })()
            });
            if p.call_invalid_rules {
                alt!(p, p.invalid_comprehension());
            }
            Ok(None)
        })
    }

    fn setcomp(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            alt!(p, {
                (|| {
                    let open = m!(p.tok("{"));
                    m!(p.named_expression());
                    m!(p.for_if_clauses());
                    m!(p.tok("}"));
                    Ok(Some(node(ExprKind::SetComp, p.line(open), p.tokens[open].col_offset)))
                })()
            });
            if p.call_invalid_rules {
                alt!(p, p.invalid_comprehension());
            }
            Ok(None)
        })
    }

    fn genexp(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            alt!(p, {
                (|| {
                    let open = m!(p.tok("("));
                    m!(p.group(|p| p.assignment_or_expression()));
                    m!(p.for_if_clauses());
                    m!(p.tok(")"));
                    Ok(Some(node(
                        ExprKind::GeneratorExp,
                        p.line(open),
                        p.tokens[open].col_offset,
                    )))
                })()
            });
            if p.call_invalid_rules {
                alt!(p, p.invalid_comprehension());
            }
            Ok(None)
        })
    }

    /// assignment_expression | expression !':='
    fn assignment_or_expression(&mut self) -> PResult<ExprRef> {
        alt!(self, self.assignment_expression());
        let a = m!(self.expression());
        if self.look_tok(":=")? {
            return Ok(None);
        }
        Ok(Some(a))
    }

    fn dictcomp(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            alt!(p, {
                (|| {
                    let open = m!(p.tok("{"));
                    m!(p.kvpair());
                    m!(p.for_if_clauses());
                    m!(p.tok("}"));
                    Ok(Some(node(ExprKind::DictComp, p.line(open), p.tokens[open].col_offset)))
                })()
            });
            if p.call_invalid_rules {
                alt!(p, p.invalid_dict_comprehension());
            }
            Ok(None)
        })
    }

    // Function call arguments

    fn arguments(&mut self) -> PResult<CallArgs> {
        self.rule(|p| {
            p.ensure()?;
            if let Some((Memo::Args(value), end)) = p.memo.get(&(p.mark, Rule::Arguments)) {
                let (value, end) = (value.clone(), *end);
                p.mark = end;
                return Ok(value);
            }
            let start = p.mark;
            let value = p.arguments_body()?;
            if value.is_none() {
                p.mark = start;
            }
            p.memo
                .insert((start, Rule::Arguments), (Memo::Args(value.clone()), p.mark));
            Ok(value)
        })
    }

    fn arguments_body(&mut self) -> PResult<CallArgs> {
        alt!(self, {
            (|| {
                let a = m!(self.args());
                self.tok(",")?;
                if !self.look_tok(")")? {
                    return Ok(None);
                }
                Ok(Some(a))
            })()
        });
        if self.call_invalid_rules {
            alt!(self, {
                (|| {
                    m!(self.invalid_arguments());
                    Ok(None::<CallArgs>)
                })()
            });
        }
        Ok(None)
    }

    /// starred_expression | (assignment_expression | expression !':=') !'='
    fn positional_argument(&mut self) -> PResult<ExprRef> {
        self.group(|p| {
            alt!(p, p.starred_expression());
            let a = m!(p.group(|p| p.assignment_or_expression()));
            if p.look_tok("=")? {
                return Ok(None);
            }
            Ok(Some(a))
        })
    }

    fn args(&mut self) -> PResult<CallArgs> {
        self.rule(|p| {
            alt!(p, {
                (|| {
                    let a = m!(p.gather(",", |p| p.positional_argument()));
                    let b = p.group(|p| {
                        m!(p.tok(","));
                        p.kwargs()
                    })?;
                    Ok(Some(collect_call_seqs(a, b.unwrap_or_default())))
                })()
            });
            let a = m!(p.kwargs());
            Ok(Some(collect_call_seqs(Vec::new(), a)))
        })
    }

    fn kwargs(&mut self) -> PResult<Vec<KeywordOrStarred>> {
        self.rule(|p| {
            alt!(p, {
                (|| {
                    let mut a = m!(p.gather(",", |p| p.kwarg_or_starred()));
                    m!(p.tok(","));
                    let b = m!(p.gather(",", |p| p.kwarg_or_double_starred()));
                    a.extend(b);
                    Ok(Some(a))
                })()
            });
            alt!(p, p.gather(",", |p| p.kwarg_or_starred()));
            p.gather(",", |p| p.kwarg_or_double_starred())
        })
    }

    fn starred_expression(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            if p.call_invalid_rules {
                alt!(p, p.invalid_starred_expression());
            }
            alt!(p, {
                (|| {
                    let star = m!(p.tok("*"));
                    let a = m!(p.expression());
                    Ok(Some(node(
                        ExprKind::Starred(a),
                        p.line(star),
                        p.tokens[star].col_offset,
                    )))
                })()
            });
            m!(p.tok("*"));
            Err(p.raise_syntax("Invalid star expression"))
        })
    }

    /// NAME '=' expression
    fn keyword_argument(&mut self) -> PResult<KeywordOrStarred> {
        let a = m!(self.name_token());
        m!(self.tok("="));
        let b = m!(self.expression());
        let arg = match &a.kind {
            ExprKind::Name(name) => Some(name.clone()),
            _ => None,
        };
        Ok(Some(KeywordOrStarred::Keyword(Keyword { arg, value: b })))
    }

    fn kwarg_or_starred(&mut self) -> PResult<KeywordOrStarred> {
        self.rule(|p| {
            if p.call_invalid_rules {
                alt!(p, p.invalid_kwarg());
            }
            alt!(p, p.keyword_argument());
            let a = m!(p.starred_expression());
            Ok(Some(KeywordOrStarred::Starred(a)))
        })
    }

    fn kwarg_or_double_starred(&mut self) -> PResult<KeywordOrStarred> {
        self.rule(|p| {
            if p.call_invalid_rules {
                alt!(p, p.invalid_kwarg());
            }
            alt!(p, p.keyword_argument());
            m!(p.tok("**"));
            let a = m!(p.expression());
            Ok(Some(KeywordOrStarred::Keyword(Keyword { arg: None, value: a })))
        })
    }

    // Assignment targets

    fn star_targets(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            alt!(p, {
                (|| {
                    let a = m!(p.star_target());
                    if p.look_tok(",")? {
                        return Ok(None);
                    }
                    Ok(Some(a))
                })()
            });
            let a = m!(p.star_target());
            p.loop0(|p| {
                p.group(|p| {
                    m!(p.tok(","));
                    p.star_target()
                })
            })?;
            p.tok(",")?;
            Ok(Some(a))
        })
    }

    fn star_targets_list_seq(&mut self) -> PResult<()> {
        self.rule(|p| {
            m!(p.gather(",", |p| p.star_target()));
            p.tok(",")?;
            Ok(Some(()))
        })
    }

    fn star_targets_tuple_seq(&mut self) -> PResult<()> {
        self.rule(|p| {
            alt!(p, {
                (|| {
                    m!(p.star_target());
                    m!(p.loop1(|p| {
                        p.group(|p| {
                            m!(p.tok(","));
                            p.star_target()
                        })
                    }));
                    p.tok(",")?;
                    Ok(Some(()))
                })()
            });
            m!(p.star_target());
            m!(p.tok(","));
            Ok(Some(()))
        })
    }

    fn star_target(&mut self) -> PResult<ExprRef> {
        self.memoized(Rule::StarTarget, |p| {
            alt!(p, {
                (|| {
                    m!(p.tok("*"));
                    p.group(|p| {
                        if p.look_tok("*")? {
                            return Ok(None);
                        }
                        p.star_target()
                    })
                })()
            });
            p.target_with_star_atom()
        })
    }

    fn target_with_star_atom(&mut self) -> PResult<ExprRef> {
        self.memoized(Rule::TargetWithStarAtom, |p| {
            alt!(p, {
                (|| {
                    let a = m!(p.t_primary());
                    m!(p.tok("."));
                    m!(p.name_token());
                    if p.look(|p| p.t_lookahead())? {
                        return Ok(None);
                    }
                    Ok(Some(a))
                })()
            });
            alt!(p, {
                (|| {
                    let a = m!(p.t_primary());
                    m!(p.tok("["));
                    m!(p.slices());
                    m!(p.tok("]"));
                    if p.look(|p| p.t_lookahead())? {
                        return Ok(None);
                    }
                    Ok(Some(a))
                })()
            });
            p.star_atom()
        })
    }

    fn star_atom(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            alt!(p, p.name_token());
            alt!(p, {
                (|| {
                    m!(p.tok("("));
                    let a = m!(p.target_with_star_atom());
                    m!(p.tok(")"));
                    Ok(Some(a))
                })()
            });
            alt!(p, {
                (|| {
                    let open = m!(p.tok("("));
                    p.star_targets_tuple_seq()?;
                    m!(p.tok(")"));
                    Ok(Some(node(
                        ExprKind::Tuple(Vec::new()),
                        p.line(open),
                        p.tokens[open].col_offset,
                    )))
                })()
            });
            let open = m!(p.tok("["));
            p.star_targets_list_seq()?;
            m!(p.tok("]"));
            Ok(Some(node(
                ExprKind::List(Vec::new()),
                p.line(open),
                p.tokens[open].col_offset,
            )))
        })
    }

    fn t_primary(&mut self) -> PResult<ExprRef> {
        self.left_recursive(Rule::TPrimary, |p| {
            alt!(p, {
                (|| {
                    let a = m!(p.t_primary());
                    m!(p.tok("."));
                    m!(p.name_token());
                    if !p.look(|p| p.t_lookahead())? {
                        return Ok(None);
                    }
                    Ok(Some(a))
                })()
            });
            alt!(p, {
                (|| {
                    let a = m!(p.t_primary());
                    m!(p.tok("["));
                    m!(p.slices());
                    m!(p.tok("]"));
                    if !p.look(|p| p.t_lookahead())? {
                        return Ok(None);
                    }
                    Ok(Some(a))
                })()
            });
            alt!(p, {
                (|| {
                    let a = m!(p.t_primary());
                    m!(p.genexp());
                    if !p.look(|p| p.t_lookahead())? {
                        return Ok(None);
                    }
                    Ok(Some(a))
                })()
            });
            alt!(p, {
                (|| {
                    let a = m!(p.t_primary());
                    m!(p.tok("("));
                    p.arguments()?;
                    m!(p.tok(")"));
                    if !p.look(|p| p.t_lookahead())? {
                        return Ok(None);
                    }
                    Ok(Some(a))
                })()
            });
            let a = m!(p.atom());
            if !p.look(|p| p.t_lookahead())? {
                return Ok(None);
            }
            Ok(Some(a))
        })
    }

    fn t_lookahead(&mut self) -> PResult<usize> {
        self.rule(|p| {
            alt!(p, p.tok("("));
            alt!(p, p.tok("["));
            p.tok(".")
        })
    }

    // ---------------------------------------------------------------------------------------------------------
    // Rules that explain a failure; each returns no match unless it raises

    fn invalid_arguments(&mut self) -> PResult<()> {
        self.rule(|p| {
            inv!(p, {
                (|| {
                    m!(p.group(|p| {
                        alt!(p, {
                            (|| {
                                m!(p.gather(",", |p| p.positional_argument()));
                                m!(p.tok(","));
                                m!(p.kwargs());
                                Ok(Some(()))
                            })()
                        });
                        m!(p.kwargs());
                        Ok(Some(()))
                    }));
                    let a = m!(p.tok(","));
                    m!(p.gather(",", |p| {
                        p.group(|p| {
                            let s = m!(p.starred_expression());
                            if p.look_tok("=")? {
                                return Ok(None);
                            }
                            Ok(Some(s))
                        })
                    }));
                    let lineno = p.line(a);
                    Err(p.raise_at(
                        "SyntaxError",
                        "iterable argument unpacking follows keyword argument unpacking",
                        lineno,
                    ))
                })()
            });
            inv!(p, {
                (|| {
                    let a = m!(p.expression());
                    m!(p.for_if_clauses());
                    m!(p.tok(","));
                    p.group(|p| {
                        alt!(p, {
                            (|| {
                                m!(p.args());
                                Ok(Some(()))
                            })()
                        });
                        m!(p.expression());
                        m!(p.for_if_clauses());
                        Ok(Some(()))
                    })?;
                    Err(p.raise_at("SyntaxError", "Generator expression must be parenthesized", a.lineno))
                })()
            });
            inv!(p, {
                (|| {
                    let a = m!(p.name_token());
                    m!(p.tok("="));
                    m!(p.expression());
                    m!(p.for_if_clauses());
                    Err(p.raise_at(
                        "SyntaxError",
                        "invalid syntax. Maybe you meant '==' or ':=' instead of '='?",
                        a.lineno,
                    ))
                })()
            });
            inv!(p, {
                (|| {
                    p.group(|p| {
                        m!(p.args());
                        m!(p.tok(","));
                        Ok(Some(()))
                    })?;
                    let a = m!(p.name_token());
                    m!(p.tok("="));
                    let follows = p.look(|p| {
                        p.group(|p| {
                            alt!(p, p.tok(","));
                            p.tok(")")
                        })
                    })?;
                    if !follows {
                        return Ok(None);
                    }
                    Err(p.raise_at("SyntaxError", "expected argument value expression", a.lineno))
                })()
            });
            inv!(p, {
                (|| {
                    let a = m!(p.args());
                    m!(p.for_if_clauses());
                    // A lone argument before the clauses is the generator expression of the call.
                    if a.args.len() <= 1 {
                        return Ok(Some(()));
                    }
                    let lineno = a.args[a.args.len() - 1].lineno;
                    Err(p.raise_at("SyntaxError", "Generator expression must be parenthesized", lineno))
                })()
            });
            inv!(p, {
                (|| {
                    m!(p.args());
                    m!(p.tok(","));
                    let a = m!(p.expression());
                    m!(p.for_if_clauses());
                    Err(p.raise_at("SyntaxError", "Generator expression must be parenthesized", a.lineno))
                })()
            });
            inv!(p, {
                (|| {
                    let a = m!(p.args());
                    m!(p.tok(","));
                    m!(p.args());
                    let message = if a.keywords.iter().any(|keyword| keyword.arg.is_none()) {
                        "positional argument follows keyword argument unpacking"
                    } else {
                        "positional argument follows keyword argument"
                    };
                    Err(p.raise_syntax(message))
                })()
            });
            Ok(None)
        })
    }

    fn invalid_kwarg(&mut self) -> PResult<KeywordOrStarred> {
        self.rule(|p| {
            inv!(p, {
                (|| {
                    let a = m!(p.group(|p| {
                        alt!(p, p.tok("True"));
                        alt!(p, p.tok("False"));
                        p.tok("None")
                    }));
                    m!(p.tok("="));
                    let (text, lineno) = (p.tokens[a].text.clone(), p.line(a));
                    Err(p.raise_at("SyntaxError", format!("cannot assign to {text}"), lineno))
                })()
            });
            inv!(p, {
                (|| {
                    let a = m!(p.name_token());
                    m!(p.tok("="));
                    m!(p.expression());
                    m!(p.for_if_clauses());
                    Err(p.raise_at(
                        "SyntaxError",
                        "invalid syntax. Maybe you meant '==' or ':=' instead of '='?",
                        a.lineno,
                    ))
                })()
            });
            inv!(p, {
                (|| {
                    let name_assigned = p.look(|p| {
                        p.group(|p| {
                            m!(p.name_token());
                            p.tok("=")
                        })
                    })?;
                    if name_assigned {
                        return Ok(None);
                    }
                    let a = m!(p.expression());
                    m!(p.tok("="));
                    Err(p.raise_at(
                        "SyntaxError",
                        "expression cannot contain assignment, perhaps you meant \"==\"?",
                        a.lineno,
                    ))
                })()
            });
            inv!(p, {
                (|| {
                    let a = m!(p.tok("**"));
                    m!(p.expression());
                    m!(p.tok("="));
                    m!(p.expression());
                    let lineno = p.line(a);
                    Err(p.raise_at("SyntaxError", "cannot assign to keyword argument unpacking", lineno))
                })()
            });
            Ok(None)
        })
    }

    fn expression_without_invalid(&mut self) -> PResult<ExprRef> {
        let previous = self.call_invalid_rules;
        self.call_invalid_rules = false;
        let result = self.rule(|p| {
            alt!(p, p.if_expression());
            alt!(p, p.disjunction());
            p.lambdef()
        });
        self.call_invalid_rules = previous;
        result
    }

    fn is_legacy_statement(name: &ExprRef) -> bool {
        matches!(&name.kind, ExprKind::Name(id) if id == "print" || id == "exec")
    }

    fn invalid_legacy_expression(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            inv!(p, {
                (|| {
                    let a = m!(p.name_token());
                    if p.look_tok("(")? {
                        return Ok(None);
                    }
                    m!(p.star_expressions());
                    if Self::is_legacy_statement(&a) {
                        let name = match &a.kind {
                            ExprKind::Name(id) => id.clone(),
                            _ => String::new(),
                        };
                        return Err(p.raise_at(
                            "SyntaxError",
                            format!("Missing parentheses in call to '{name}'. Did you mean {name}(...)?"),
                            a.lineno,
                        ));
                    }
                    Ok(Some(()))
                })()
            });
            Ok(None)
        })
    }

    fn invalid_expression(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            inv!(p, {
                (|| {
                    let excluded = p.look(|p| {
                        p.group(|p| {
                            alt!(p, {
                                (|| {
                                    m!(p.name_token());
                                    m!(p.kind(TokenKind::String));
                                    Ok(Some(()))
                                })()
                            });
                            m!(p.soft_keyword());
                            Ok(Some(()))
                        })
                    })?;
                    if excluded {
                        return Ok(None);
                    }
                    let a = m!(p.disjunction());
                    m!(p.expression_without_invalid());
                    if Self::is_legacy_statement(&a) {
                        return Ok(Some(()));
                    }
                    if p.mark == 0 || p.tokens[p.mark - 1].level == 0 {
                        return Ok(Some(()));
                    }
                    Err(p.raise_at("SyntaxError", "invalid syntax. Perhaps you forgot a comma?", a.lineno))
                })()
            });
            inv!(p, {
                (|| {
                    let a = m!(p.disjunction());
                    m!(p.tok("if"));
                    m!(p.disjunction());
                    let follows = p.look(|p| {
                        p.group(|p| {
                            alt!(p, p.tok("else"));
                            p.tok(":")
                        })
                    })?;
                    if follows {
                        return Ok(None);
                    }
                    Err(p.raise_at("SyntaxError", "expected 'else' after 'if' expression", a.lineno))
                })()
            });
            inv!(p, {
                (|| {
                    let a = m!(p.tok("lambda"));
                    p.lambda_params()?;
                    m!(p.tok(":"));
                    if !p.look(|p| p.kind(TokenKind::FStringMiddle))? {
                        return Ok(None);
                    }
                    let lineno = p.line(a);
                    Err(p.raise_at(
                        "SyntaxError",
                        "f-string: lambda expressions are not allowed without parentheses",
                        lineno,
                    ))
                })()
            });
            Ok(None)
        })
    }

    fn invalid_named_expression(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            p.ensure()?;
            if let Some((_, end)) = p.memo.get(&(p.mark, Rule::InvalidNamedExpression)) {
                p.mark = *end;
                return Ok(None);
            }
            let start = p.mark;
            let result = p.invalid_named_expression_body()?;
            p.mark = start;
            p.memo
                .insert((start, Rule::InvalidNamedExpression), (Memo::Expr(None), p.mark));
            Ok(result)
        })
    }

    fn invalid_named_expression_body(&mut self) -> PResult<ExprRef> {
        let p = self;
        inv!(p, {
            (|| {
                let a = m!(p.expression());
                m!(p.tok(":="));
                m!(p.expression());
                Err(p.raise_at(
                    "SyntaxError",
                    format!("cannot use assignment expressions with {}", a.kind.target_name()),
                    a.lineno,
                ))
            })()
        });
        inv!(p, {
            (|| {
                let a = m!(p.name_token());
                m!(p.tok("="));
                m!(p.bitwise_or());
                let follows = p.look(|p| {
                    p.group(|p| {
                        alt!(p, p.tok("="));
                        p.tok(":=")
                    })
                })?;
                if follows {
                    return Ok(None);
                }
                Err(p.raise_at(
                    "SyntaxError",
                    "invalid syntax. Maybe you meant '==' or ':=' instead of '='?",
                    a.lineno,
                ))
            })()
        });
        inv!(p, {
            (|| {
                let excluded = p.look(|p| {
                    p.group(|p| {
                        alt!(p, {
                            (|| {
                                m!(p.list());
                                Ok(Some(()))
                            })()
                        });
                        alt!(p, {
                            (|| {
                                m!(p.tuple());
                                Ok(Some(()))
                            })()
                        });
                        alt!(p, {
                            (|| {
                                m!(p.genexp());
                                Ok(Some(()))
                            })()
                        });
                        for text in ["True", "None", "False"] {
                            alt!(p, {
                                (|| {
                                    m!(p.tok(text));
                                    Ok(Some(()))
                                })()
                            });
                        }
                        Ok(None)
                    })
                })?;
                if excluded {
                    return Ok(None);
                }
                let a = m!(p.bitwise_or());
                m!(p.tok("="));
                m!(p.bitwise_or());
                let follows = p.look(|p| {
                    p.group(|p| {
                        alt!(p, p.tok("="));
                        p.tok(":=")
                    })
                })?;
                if follows {
                    return Ok(None);
                }
                Err(p.raise_at(
                    "SyntaxError",
                    format!(
                        "cannot assign to {} here. Maybe you meant '==' instead of '='?",
                        a.kind.target_name()
                    ),
                    a.lineno,
                ))
            })()
        });
        Ok(None)
    }

    fn invalid_comprehension(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            inv!(p, {
                (|| {
                    m!(p.group(|p| {
                        alt!(p, p.tok("["));
                        alt!(p, p.tok("("));
                        p.tok("{")
                    }));
                    let a = m!(p.starred_expression());
                    m!(p.for_if_clauses());
                    Err(p.raise_at(
                        "SyntaxError",
                        "iterable unpacking cannot be used in comprehension",
                        a.lineno,
                    ))
                })()
            });
            inv!(p, {
                (|| {
                    m!(p.group(|p| {
                        alt!(p, p.tok("["));
                        p.tok("{")
                    }));
                    let a = m!(p.star_named_expression());
                    m!(p.tok(","));
                    m!(p.star_named_expressions());
                    m!(p.for_if_clauses());
                    Err(p.raise_at(
                        "SyntaxError",
                        "did you forget parentheses around the comprehension target?",
                        a.lineno,
                    ))
                })()
            });
            inv!(p, {
                (|| {
                    m!(p.group(|p| {
                        alt!(p, p.tok("["));
                        p.tok("{")
                    }));
                    let a = m!(p.star_named_expression());
                    m!(p.tok(","));
                    m!(p.for_if_clauses());
                    Err(p.raise_at(
                        "SyntaxError",
                        "did you forget parentheses around the comprehension target?",
                        a.lineno,
                    ))
                })()
            });
            Ok(None)
        })
    }

    fn invalid_dict_comprehension(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            inv!(p, {
                (|| {
                    m!(p.tok("{"));
                    let a = m!(p.tok("**"));
                    m!(p.bitwise_or());
                    m!(p.for_if_clauses());
                    m!(p.tok("}"));
                    let lineno = p.line(a);
                    Err(p.raise_at(
                        "SyntaxError",
                        "dict unpacking cannot be used in dict comprehension",
                        lineno,
                    ))
                })()
            });
            Ok(None)
        })
    }

    fn invalid_default(&mut self) -> PResult<()> {
        self.rule(|p| {
            inv!(p, {
                (|| {
                    let a = m!(p.tok("="));
                    let follows = p.look(|p| {
                        p.group(|p| {
                            alt!(p, p.tok(")"));
                            p.tok(",")
                        })
                    })?;
                    if !follows {
                        return Ok(None);
                    }
                    let lineno = p.line(a);
                    Err(p.raise_at("SyntaxError", "expected default value expression", lineno))
                })()
            });
            Ok(None)
        })
    }

    /// lambda_slash_no_default | lambda_slash_with_default
    fn lambda_slash(&mut self) -> PResult<()> {
        self.group(|p| {
            alt!(p, p.lambda_slash_no_default());
            p.lambda_slash_with_default()
        })
    }

    fn invalid_lambda_parameters(&mut self) -> PResult<()> {
        self.rule(|p| {
            inv!(p, {
                (|| {
                    let a = m!(p.tok("/"));
                    m!(p.tok(","));
                    let lineno = p.line(a);
                    Err(p.raise_at("SyntaxError", "at least one argument must precede /", lineno))
                })()
            });
            inv!(p, {
                (|| {
                    m!(p.lambda_slash());
                    p.loop0(|p| p.lambda_param_maybe_default())?;
                    let a = m!(p.tok("/"));
                    let lineno = p.line(a);
                    Err(p.raise_at("SyntaxError", "/ may appear only once", lineno))
                })()
            });
            inv!(p, {
                (|| {
                    p.lambda_slash_no_default()?;
                    p.loop0(|p| p.lambda_param_no_default())?;
                    m!(p.invalid_lambda_parameters_helper());
                    let a = m!(p.lambda_param_no_default());
                    Err(p.raise_at(
                        "SyntaxError",
                        "parameter without a default follows parameter with a default",
                        a.lineno,
                    ))
                })()
            });
            inv!(p, {
                (|| {
                    p.loop0(|p| p.lambda_param_no_default())?;
                    let a = m!(p.tok("("));
                    m!(p.gather(",", |p| p.lambda_param()));
                    p.tok(",")?;
                    m!(p.tok(")"));
                    let lineno = p.line(a);
                    Err(p.raise_at(
                        "SyntaxError",
                        "Lambda expression parameters cannot be parenthesized",
                        lineno,
                    ))
                })()
            });
            inv!(p, {
                (|| {
                    p.lambda_slash()?;
                    p.loop0(|p| p.lambda_param_maybe_default())?;
                    m!(p.tok("*"));
                    m!(p.group(|p| {
                        alt!(p, {
                            (|| {
                                m!(p.tok(","));
                                Ok(Some(()))
                            })()
                        });
                        m!(p.lambda_param_no_default());
                        Ok(Some(()))
                    }));
                    p.loop0(|p| p.lambda_param_maybe_default())?;
                    let a = m!(p.tok("/"));
                    let lineno = p.line(a);
                    Err(p.raise_at("SyntaxError", "/ must be ahead of *", lineno))
                })()
            });
            inv!(p, {
                (|| {
                    m!(p.loop1(|p| p.lambda_param_maybe_default()));
                    m!(p.tok("/"));
                    let a = m!(p.tok("*"));
                    let lineno = p.line(a);
                    Err(p.raise_at("SyntaxError", "expected comma between / and *", lineno))
                })()
            });
            Ok(None)
        })
    }

    fn invalid_lambda_parameters_helper(&mut self) -> PResult<()> {
        self.rule(|p| {
            alt!(p, p.lambda_slash_with_default());
            m!(p.loop1(|p| p.lambda_param_with_default()));
            Ok(Some(()))
        })
    }

    fn invalid_lambda_star_etc(&mut self) -> PResult<()> {
        self.rule(|p| {
            inv!(p, {
                (|| {
                    m!(p.tok("*"));
                    m!(p.group(|p| {
                        alt!(p, p.tok(":"));
                        m!(p.tok(","));
                        p.group(|p| {
                            alt!(p, p.tok(":"));
                            p.tok("**")
                        })
                    }));
                    Err(p.raise_syntax("named arguments must follow bare *"))
                })()
            });
            inv!(p, {
                (|| {
                    m!(p.tok("*"));
                    m!(p.lambda_param());
                    let a = m!(p.tok("="));
                    let lineno = p.line(a);
                    Err(p.raise_at(
                        "SyntaxError",
                        "var-positional argument cannot have default value",
                        lineno,
                    ))
                })()
            });
            inv!(p, {
                (|| {
                    m!(p.tok("*"));
                    m!(p.group(|p| {
                        alt!(p, {
                            (|| {
                                m!(p.lambda_param_no_default());
                                Ok(Some(()))
                            })()
                        });
                        m!(p.tok(","));
                        Ok(Some(()))
                    }));
                    p.loop0(|p| p.lambda_param_maybe_default())?;
                    let a = m!(p.tok("*"));
                    m!(p.group(|p| {
                        alt!(p, {
                            (|| {
                                m!(p.lambda_param_no_default());
                                Ok(Some(()))
                            })()
                        });
                        m!(p.tok(","));
                        Ok(Some(()))
                    }));
                    let lineno = p.line(a);
                    Err(p.raise_at("SyntaxError", "* argument may appear only once", lineno))
                })()
            });
            Ok(None)
        })
    }

    fn invalid_lambda_kwds(&mut self) -> PResult<()> {
        self.rule(|p| {
            inv!(p, {
                (|| {
                    m!(p.tok("**"));
                    m!(p.lambda_param());
                    let a = m!(p.tok("="));
                    let lineno = p.line(a);
                    Err(p.raise_at("SyntaxError", "var-keyword argument cannot have default value", lineno))
                })()
            });
            inv!(p, {
                (|| {
                    m!(p.tok("**"));
                    m!(p.lambda_param());
                    m!(p.tok(","));
                    let a = m!(p.lambda_param());
                    Err(p.raise_at("SyntaxError", "arguments cannot follow var-keyword argument", a.lineno))
                })()
            });
            inv!(p, {
                (|| {
                    m!(p.tok("**"));
                    m!(p.lambda_param());
                    m!(p.tok(","));
                    let a = m!(p.group(|p| {
                        alt!(p, p.tok("*"));
                        alt!(p, p.tok("**"));
                        p.tok("/")
                    }));
                    let lineno = p.line(a);
                    Err(p.raise_at("SyntaxError", "arguments cannot follow var-keyword argument", lineno))
                })()
            });
            Ok(None)
        })
    }

    fn invalid_for_target(&mut self) -> PResult<Comprehension> {
        self.rule(|p| {
            inv!(p, {
                (|| {
                    p.kind(TokenKind::Async)?;
                    m!(p.tok("for"));
                    let a = m!(p.star_expressions());
                    match invalid_target(&a) {
                        Some(target) => Err(p.raise_at(
                            "SyntaxError",
                            format!("cannot assign to {}", target.kind.target_name()),
                            target.lineno,
                        )),
                        None => Ok(Some(())),
                    }
                })()
            });
            Ok(None)
        })
    }

    fn invalid_group(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            inv!(p, {
                (|| {
                    m!(p.tok("("));
                    let a = m!(p.starred_expression());
                    m!(p.tok(")"));
                    Err(p.raise_at("SyntaxError", "cannot use starred expression here", a.lineno))
                })()
            });
            inv!(p, {
                (|| {
                    m!(p.tok("("));
                    let a = m!(p.tok("**"));
                    m!(p.expression());
                    m!(p.tok(")"));
                    let lineno = p.line(a);
                    Err(p.raise_at("SyntaxError", "cannot use double starred expression here", lineno))
                })()
            });
            Ok(None)
        })
    }

    fn invalid_double_starred_kvpairs(&mut self) -> PResult<()> {
        self.rule(|p| {
            alt!(p, {
                (|| {
                    m!(p.gather(",", |p| p.double_starred_kvpair()));
                    m!(p.tok(","));
                    m!(p.invalid_kvpair());
                    Ok(Some(()))
                })()
            });
            inv!(p, {
                (|| {
                    m!(p.expression());
                    m!(p.tok(":"));
                    let a = m!(p.tok("*"));
                    m!(p.bitwise_or());
                    let lineno = p.line(a);
                    Err(p.raise_at(
                        "SyntaxError",
                        "cannot use a starred expression in a dictionary value",
                        lineno,
                    ))
                })()
            });
            inv!(p, {
                (|| {
                    m!(p.expression());
                    let a = m!(p.tok(":"));
                    let follows = p.look(|p| {
                        p.group(|p| {
                            alt!(p, p.tok("}"));
                            p.tok(",")
                        })
                    })?;
                    if !follows {
                        return Ok(None);
                    }
                    let lineno = p.line(a);
                    Err(p.raise_at(
                        "SyntaxError",
                        "expression expected after dictionary key and ':'",
                        lineno,
                    ))
                })()
            });
            Ok(None)
        })
    }

    fn invalid_kvpair(&mut self) -> PResult<()> {
        self.rule(|p| {
            inv!(p, {
                (|| {
                    let a = m!(p.expression());
                    if p.look_tok(":")? {
                        return Ok(None);
                    }
                    Err(p.raise_at("SyntaxError", "':' expected after dictionary key", a.lineno))
                })()
            });
            inv!(p, {
                (|| {
                    m!(p.expression());
                    m!(p.tok(":"));
                    let a = m!(p.tok("*"));
                    m!(p.bitwise_or());
                    let lineno = p.line(a);
                    Err(p.raise_at(
                        "SyntaxError",
                        "cannot use a starred expression in a dictionary value",
                        lineno,
                    ))
                })()
            });
            inv!(p, {
                (|| {
                    m!(p.expression());
                    let a = m!(p.tok(":"));
                    let follows = p.look(|p| {
                        p.group(|p| {
                            alt!(p, p.tok("}"));
                            p.tok(",")
                        })
                    })?;
                    if !follows {
                        return Ok(None);
                    }
                    let lineno = p.line(a);
                    Err(p.raise_at(
                        "SyntaxError",
                        "expression expected after dictionary key and ':'",
                        lineno,
                    ))
                })()
            });
            Ok(None)
        })
    }

    fn invalid_starred_expression(&mut self) -> PResult<ExprRef> {
        self.rule(|p| {
            inv!(p, {
                (|| {
                    let a = m!(p.tok("*"));
                    m!(p.expression());
                    m!(p.tok("="));
                    m!(p.expression());
                    let lineno = p.line(a);
                    Err(p.raise_at("SyntaxError", "cannot assign to iterable argument unpacking", lineno))
                })()
            });
            Ok(None)
        })
    }

    /// yield_expr | star_expressions
    fn field_expression(&mut self) -> PResult<ExprRef> {
        self.group(|p| {
            alt!(p, p.yield_expr());
            p.star_expressions()
        })
    }

    /// The start of a replacement field up to its conversion: '{' expression '='? ['!' NAME]
    fn field_head(&mut self, with_conversion: bool) -> PResult<()> {
        m!(self.tok("{"));
        m!(self.field_expression());
        self.tok("=")?;
        if with_conversion {
            self.group(|p| {
                m!(p.tok("!"));
                p.name_token()
            })?;
        }
        Ok(Some(()))
    }

    fn invalid_replacement_field(&mut self) -> PResult<()> {
        self.rule(|p| {
            let before: [(&str, &str); 4] = [
                ("=", "f-string: valid expression required before '='"),
                ("!", "f-string: valid expression required before '!'"),
                (":", "f-string: valid expression required before ':'"),
                ("}", "f-string: valid expression required before '}'"),
            ];
            for (text, message) in before {
                inv!(p, {
                    (|| {
                        m!(p.tok("{"));
                        let a = m!(p.tok(text));
                        let lineno = p.line(a);
                        Err(p.raise_at("SyntaxError", message, lineno))
                    })()
                });
            }
            inv!(p, {
                (|| {
                    m!(p.tok("{"));
                    if p.look(|p| p.field_expression())? {
                        return Ok(None);
                    }
                    Err(p.raise_on_next_token("f-string: expecting a valid expression after '{'"))
                })()
            });
            inv!(p, {
                (|| {
                    m!(p.tok("{"));
                    m!(p.field_expression());
                    let follows = p.look(|p| {
                        p.group(|p| {
                            alt!(p, p.tok("="));
                            alt!(p, p.tok("!"));
                            alt!(p, p.tok(":"));
                            p.tok("}")
                        })
                    })?;
                    if follows {
                        return Ok(None);
                    }
                    Err(p.raise_on_next_token("f-string: expecting '=', or '!', or ':', or '}'"))
                })()
            });
            inv!(p, {
                (|| {
                    m!(p.tok("{"));
                    m!(p.field_expression());
                    m!(p.tok("="));
                    let follows = p.look(|p| {
                        p.group(|p| {
                            alt!(p, p.tok("!"));
                            alt!(p, p.tok(":"));
                            p.tok("}")
                        })
                    })?;
                    if follows {
                        return Ok(None);
                    }
                    Err(p.raise_on_next_token("f-string: expecting '!', or ':', or '}'"))
                })()
            });
            alt!(p, {
                (|| {
                    m!(p.field_head(false));
                    m!(p.invalid_conversion_character());
                    Ok(None::<()>)
                })()
            });
            inv!(p, {
                (|| {
                    m!(p.field_head(true));
                    let follows = p.look(|p| {
                        p.group(|p| {
                            alt!(p, p.tok(":"));
                            p.tok("}")
                        })
                    })?;
                    if follows {
                        return Ok(None);
                    }
                    Err(p.raise_on_next_token("f-string: expecting ':' or '}'"))
                })()
            });
            inv!(p, {
                (|| {
                    m!(p.field_head(true));
                    m!(p.tok(":"));
                    p.loop0(|p| p.fstring_format_spec())?;
                    if p.look_tok("}")? {
                        return Ok(None);
                    }
                    Err(p.raise_on_next_token("f-string: expecting '}', or format specs"))
                })()
            });
            inv!(p, {
                (|| {
                    m!(p.field_head(true));
                    if p.look_tok("}")? {
                        return Ok(None);
                    }
                    Err(p.raise_on_next_token("f-string: expecting '}'"))
                })()
            });
            Ok(None)
        })
    }

    fn invalid_conversion_character(&mut self) -> PResult<()> {
        self.rule(|p| {
            inv!(p, {
                (|| {
                    m!(p.tok("!"));
                    let follows = p.look(|p| {
                        p.group(|p| {
                            alt!(p, p.tok(":"));
                            p.tok("}")
                        })
                    })?;
                    if !follows {
                        return Ok(None);
                    }
                    Err(p.raise_on_next_token("f-string: missing conversion character"))
                })()
            });
            inv!(p, {
                (|| {
                    m!(p.tok("!"));
                    if p.look(|p| p.name_token())? {
                        return Ok(None);
                    }
                    Err(p.raise_on_next_token("f-string: invalid conversion character"))
                })()
            });
            Ok(None)
        })
    }
}

enum FStringPart {
    Field,
    Text(String),
}

fn call_node(func: &ExprRef, arguments: Option<CallArgs>) -> ExprRef {
    let (args, keywords) = match arguments {
        Some(call) => {
            let keywords = call
                .keywords
                .iter()
                .map(|keyword| Keyword {
                    arg: keyword.arg.clone(),
                    value: keyword.value.clone(),
                })
                .collect();
            (call.args, keywords)
        }
        None => (Vec::new(), Vec::new()),
    };
    like(
        ExprKind::Call {
            func: func.clone(),
            args,
            keywords,
        },
        func,
    )
}

/// Positional arguments followed by the starred ones among the keywords, and the keywords.
fn collect_call_seqs(mut args: Vec<ExprRef>, rest: Vec<KeywordOrStarred>) -> CallArgs {
    let mut keywords = Vec::new();
    for item in rest {
        match item {
            KeywordOrStarred::Keyword(keyword) => keywords.push(keyword),
            KeywordOrStarred::Starred(expr) => args.push(expr),
        }
    }
    CallArgs {
        args,
        keywords: Rc::new(keywords),
    }
}

/// The first part of a `for` target that cannot be assigned to.
fn invalid_target(e: &ExprRef) -> Option<ExprRef> {
    match &e.kind {
        ExprKind::List(elts) | ExprKind::Tuple(elts) => elts.iter().find_map(invalid_target),
        ExprKind::Starred(value) => invalid_target(value),
        ExprKind::Compare { left, ops, .. } => {
            if ops.first() == Some(&CmpOperator::In) {
                invalid_target(left)
            } else {
                None
            }
        }
        ExprKind::Name(_) | ExprKind::Subscript | ExprKind::Attribute { .. } => None,
        _ => Some(e.clone()),
    }
}

/// Value of a NUMBER token without its underscores; the error is the text of the `ValueError` of `int`.
fn parse_number(text: &str) -> Result<Constant, String> {
    let bytes = text.as_bytes();
    let last = bytes.last().copied().unwrap_or(b'0');
    let imaginary = last == b'j' || last == b'J';
    let lower = text.to_ascii_lowercase();
    let radix = if lower.starts_with("0x") {
        Some(16)
    } else if lower.starts_with("0o") {
        Some(8)
    } else if lower.starts_with("0b") {
        Some(2)
    } else {
        None
    };
    if let Some(radix) = radix {
        return BigInt::parse_radix(&bytes[2..], radix)
            .map(Constant::Int)
            .ok_or_else(|| "invalid literal".to_string());
    }
    if bytes.iter().all(|byte| *byte == b'0') {
        // Zeros alone are read as a machine integer, whatever their number.
        return Ok(Constant::Int(BigInt::zero()));
    }
    if bytes.iter().all(u8::is_ascii_digit) {
        let digits = bytes.len();
        if digits > MAX_STR_DIGITS {
            return Err(format!(
                "Exceeds the limit ({MAX_STR_DIGITS} digits) for integer string conversion: value has {digits} \
                 digits; use sys.set_int_max_str_digits() to increase the limit"
            ));
        }
        return BigInt::parse_radix(bytes, 10)
            .map(Constant::Int)
            .ok_or_else(|| "invalid literal".to_string());
    }
    let body = if imaginary { &text[..text.len() - 1] } else { text };
    let value: f64 = body.parse().map_err(|_| "invalid literal".to_string())?;
    Ok(if imaginary {
        Constant::Complex(value)
    } else {
        Constant::Float(value)
    })
}
