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

//! Syntax tree of an `$(eval ...)` expression, with the node kinds of the Python `ast` module that the
//! evaluator accepts.

use super::bigint::BigInt;

/// A node of the tree.
#[derive(Debug)]
pub(crate) struct Expr {
    pub kind: ExprKind,
    /// Number of nodes from this one down to its deepest leaf, a keyword argument counting as one.
    pub depth: u32,
}

/// Depth from which a tree is taken apart node by node when it is dropped, not by recursion.
const DEEP: u32 = 256;

impl Expr {
    /// A node with the depth its children give it.
    pub fn new(kind: ExprKind) -> Expr {
        let mut below = 0;
        kind.for_each_child(|child, extra| below = below.max(child.depth + extra));
        Expr { kind, depth: below + 1 }
    }
}

impl Drop for Expr {
    fn drop(&mut self) {
        if self.depth < DEEP {
            return;
        }
        let mut pending = self.kind.take_children();
        while let Some(mut child) = pending.pop() {
            if child.depth >= DEEP {
                pending.extend(child.kind.take_children());
            }
        }
    }
}

/// Value of a literal.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Constant {
    None,
    Bool(bool),
    Int(BigInt),
    Float(f64),
    Str(String),
}

/// Operator between two operands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BinOperator {
    Add,
    Sub,
    Mult,
    Div,
    FloorDiv,
    Mod,
    Pow,
}

/// Operator before one operand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UnaryOperator {
    Not,
    UAdd,
    USub,
}

/// `and` or `or`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BoolOperator {
    And,
    Or,
}

/// Operator of one step of a comparison chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CmpOperator {
    Eq,
    NotEq,
    Lt,
    LtE,
    Gt,
    GtE,
}

/// A keyword argument of a call.
#[derive(Debug)]
pub(crate) struct Keyword {
    pub arg: String,
    pub value: Expr,
}

/// What a node is, named as the classes of the Python `ast` module.
#[derive(Debug)]
pub(crate) enum ExprKind {
    Constant(Constant),
    Name(String),
    Attribute {
        value: Box<Expr>,
        attr: String,
    },
    BinOp {
        left: Box<Expr>,
        op: BinOperator,
        right: Box<Expr>,
    },
    UnaryOp {
        op: UnaryOperator,
        operand: Box<Expr>,
    },
    BoolOp {
        op: BoolOperator,
        values: Vec<Expr>,
    },
    Compare {
        left: Box<Expr>,
        ops: Vec<CmpOperator>,
        comparators: Vec<Expr>,
    },
    IfExp {
        test: Box<Expr>,
        body: Box<Expr>,
        orelse: Box<Expr>,
    },
    List(Vec<Expr>),
    Tuple(Vec<Expr>),
    Call {
        func: Box<Expr>,
        args: Vec<Expr>,
        keywords: Vec<Keyword>,
    },
}

impl ExprKind {
    /// Calls `visit` with each child node and the number of nodes that stand between it and this one.
    fn for_each_child(&self, mut visit: impl FnMut(&Expr, u32)) {
        match self {
            ExprKind::Constant(_) | ExprKind::Name(_) => {}
            ExprKind::Attribute { value, .. } => visit(value, 0),
            ExprKind::BinOp { left, right, .. } => {
                visit(left, 0);
                visit(right, 0);
            }
            ExprKind::UnaryOp { operand, .. } => visit(operand, 0),
            ExprKind::BoolOp { values, .. } => values.iter().for_each(|value| visit(value, 0)),
            ExprKind::Compare { left, comparators, .. } => {
                visit(left, 0);
                comparators.iter().for_each(|value| visit(value, 0));
            }
            ExprKind::IfExp { test, body, orelse } => {
                visit(test, 0);
                visit(body, 0);
                visit(orelse, 0);
            }
            ExprKind::List(elts) | ExprKind::Tuple(elts) => elts.iter().for_each(|value| visit(value, 0)),
            ExprKind::Call { func, args, keywords } => {
                visit(func, 0);
                args.iter().for_each(|value| visit(value, 0));
                keywords.iter().for_each(|keyword| visit(&keyword.value, 1));
            }
        }
    }

    /// Takes the child nodes out of the node, which is left a constant.
    fn take_children(&mut self) -> Vec<Expr> {
        match std::mem::replace(self, ExprKind::Constant(Constant::None)) {
            ExprKind::Constant(_) | ExprKind::Name(_) => Vec::new(),
            ExprKind::Attribute { value, .. } => vec![*value],
            ExprKind::BinOp { left, right, .. } => vec![*left, *right],
            ExprKind::UnaryOp { operand, .. } => vec![*operand],
            ExprKind::BoolOp { values, .. } => values,
            ExprKind::Compare {
                left, mut comparators, ..
            } => {
                comparators.push(*left);
                comparators
            }
            ExprKind::IfExp { test, body, orelse } => vec![*test, *body, *orelse],
            ExprKind::List(elts) | ExprKind::Tuple(elts) => elts,
            ExprKind::Call {
                func,
                mut args,
                keywords,
            } => {
                args.push(*func);
                args.extend(keywords.into_iter().map(|keyword| keyword.value));
                args
            }
        }
    }
}
