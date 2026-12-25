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

//! Syntax tree of a Python expression, with the node kinds of the `ast` module.

use std::rc::Rc;

use super::bigint::BigInt;

/// A node shared between the tree and the rules that hold it while they read on.
pub(super) type ExprRef = Rc<Expr>;

/// A node and where its text starts.
#[derive(Debug)]
pub(crate) struct Expr {
    pub kind: ExprKind,
    pub lineno: u32,
    pub col_offset: i64,
    /// Number of nodes from this one down to its deepest leaf, a keyword argument counting as one.
    pub depth: u32,
}

/// Depth from which a tree is taken apart node by node when it is dropped, not by recursion.
const DEEP: u32 = 256;

impl Expr {
    /// A node starting at a line and a column, with the depth its children give it.
    pub fn new(kind: ExprKind, lineno: u32, col_offset: i64) -> Expr {
        let mut below = 0;
        kind.for_each_child(|child, extra| below = below.max(child.depth + extra));
        Expr {
            kind,
            lineno,
            col_offset,
            depth: below + 1,
        }
    }
}

impl Drop for Expr {
    fn drop(&mut self) {
        if self.depth < DEEP {
            return;
        }
        let mut pending = self.kind.take_children();
        while let Some(child) = pending.pop() {
            if child.depth < DEEP {
                continue;
            }
            if let Ok(mut expr) = Rc::try_unwrap(child) {
                pending.extend(expr.kind.take_children());
            }
        }
    }
}

/// Value of a literal.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Constant {
    None,
    Bool(bool),
    Ellipsis,
    Int(BigInt),
    Float(f64),
    /// The imaginary part of an imaginary literal.
    Complex(f64),
    Str(String),
    Bytes(Vec<u8>),
}

/// Operator between two operands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BinOperator {
    Add,
    Sub,
    Mult,
    MatMult,
    Div,
    Mod,
    Pow,
    LShift,
    RShift,
    BitOr,
    BitXor,
    BitAnd,
    FloorDiv,
}

/// Operator before one operand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UnaryOperator {
    Invert,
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
    Is,
    IsNot,
    In,
    NotIn,
}

impl CmpOperator {
    /// Name of the node class.
    pub fn name(self) -> &'static str {
        match self {
            CmpOperator::Eq => "Eq",
            CmpOperator::NotEq => "NotEq",
            CmpOperator::Lt => "Lt",
            CmpOperator::LtE => "LtE",
            CmpOperator::Gt => "Gt",
            CmpOperator::GtE => "GtE",
            CmpOperator::Is => "Is",
            CmpOperator::IsNot => "IsNot",
            CmpOperator::In => "In",
            CmpOperator::NotIn => "NotIn",
        }
    }
}

/// A keyword argument of a call; `**mapping` has no name.
#[derive(Debug)]
pub(crate) struct Keyword {
    pub arg: Option<String>,
    pub value: ExprRef,
}

/// What a node is, named as the classes of the Python `ast` module.
#[derive(Debug)]
pub(crate) enum ExprKind {
    Constant(Constant),
    Name(String),
    Attribute {
        value: ExprRef,
        attr: String,
    },
    BinOp {
        left: ExprRef,
        op: BinOperator,
        right: ExprRef,
    },
    UnaryOp {
        op: UnaryOperator,
        operand: ExprRef,
    },
    BoolOp {
        op: BoolOperator,
        values: Vec<ExprRef>,
    },
    Compare {
        left: ExprRef,
        ops: Vec<CmpOperator>,
        comparators: Vec<ExprRef>,
    },
    IfExp {
        test: ExprRef,
        body: ExprRef,
        orelse: ExprRef,
    },
    List(Vec<ExprRef>),
    Tuple(Vec<ExprRef>),
    Call {
        func: ExprRef,
        args: Vec<ExprRef>,
        keywords: Vec<Keyword>,
    },
    Starred(ExprRef),
    // The kinds below are read for their syntax only: no rule of an expression value looks inside them.
    NamedExpr,
    Lambda,
    Dict,
    Set,
    ListComp,
    SetComp,
    DictComp,
    GeneratorExp,
    Await,
    Yield,
    YieldFrom,
    Subscript,
    Slice,
    JoinedStr,
}

impl ExprKind {
    /// Calls `visit` with each child node and the number of nodes that stand between it and this one.
    fn for_each_child(&self, mut visit: impl FnMut(&ExprRef, u32)) {
        match self {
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
            ExprKind::Starred(value) => visit(value, 0),
            _ => {}
        }
    }

    /// Takes the child nodes out of the node, which is left a constant.
    fn take_children(&mut self) -> Vec<ExprRef> {
        match std::mem::replace(self, ExprKind::Constant(Constant::None)) {
            ExprKind::Attribute { value, .. } => vec![value],
            ExprKind::BinOp { left, right, .. } => vec![left, right],
            ExprKind::UnaryOp { operand, .. } => vec![operand],
            ExprKind::BoolOp { values, .. } => values,
            ExprKind::Compare {
                left, mut comparators, ..
            } => {
                comparators.push(left);
                comparators
            }
            ExprKind::IfExp { test, body, orelse } => vec![test, body, orelse],
            ExprKind::List(elts) | ExprKind::Tuple(elts) => elts,
            ExprKind::Call {
                func,
                mut args,
                keywords,
            } => {
                args.push(func);
                args.extend(keywords.into_iter().map(|keyword| keyword.value));
                args
            }
            ExprKind::Starred(value) => vec![value],
            _ => Vec::new(),
        }
    }

    /// Name of the node class: `type(node).__name__`.
    pub fn class_name(&self) -> &'static str {
        match self {
            ExprKind::Constant(_) => "Constant",
            ExprKind::Name(_) => "Name",
            ExprKind::Attribute { .. } => "Attribute",
            ExprKind::BinOp { .. } => "BinOp",
            ExprKind::UnaryOp { .. } => "UnaryOp",
            ExprKind::BoolOp { .. } => "BoolOp",
            ExprKind::Compare { .. } => "Compare",
            ExprKind::IfExp { .. } => "IfExp",
            ExprKind::List(_) => "List",
            ExprKind::Tuple(_) => "Tuple",
            ExprKind::Call { .. } => "Call",
            ExprKind::Starred(_) => "Starred",
            ExprKind::NamedExpr => "NamedExpr",
            ExprKind::Lambda => "Lambda",
            ExprKind::Dict => "Dict",
            ExprKind::Set => "Set",
            ExprKind::ListComp => "ListComp",
            ExprKind::SetComp => "SetComp",
            ExprKind::DictComp => "DictComp",
            ExprKind::GeneratorExp => "GeneratorExp",
            ExprKind::Await => "Await",
            ExprKind::Yield => "Yield",
            ExprKind::YieldFrom => "YieldFrom",
            ExprKind::Subscript => "Subscript",
            ExprKind::Slice => "Slice",
            ExprKind::JoinedStr => "JoinedStr",
        }
    }

    /// What a syntax error calls the node: the name of an assignment target that is none.
    pub fn target_name(&self) -> &'static str {
        match self {
            ExprKind::Attribute { .. } => "attribute",
            ExprKind::Subscript => "subscript",
            ExprKind::Starred(_) => "starred",
            ExprKind::Name(_) => "name",
            ExprKind::List(_) => "list",
            ExprKind::Tuple(_) => "tuple",
            ExprKind::Lambda => "lambda",
            ExprKind::Call { .. } => "function call",
            ExprKind::BoolOp { .. } | ExprKind::BinOp { .. } | ExprKind::UnaryOp { .. } => "expression",
            ExprKind::GeneratorExp => "generator expression",
            ExprKind::Yield | ExprKind::YieldFrom => "yield expression",
            ExprKind::Await => "await expression",
            ExprKind::ListComp => "list comprehension",
            ExprKind::SetComp => "set comprehension",
            ExprKind::DictComp => "dict comprehension",
            ExprKind::Dict => "dict literal",
            ExprKind::Set => "set display",
            ExprKind::JoinedStr => "f-string expression",
            ExprKind::Constant(Constant::None) => "None",
            ExprKind::Constant(Constant::Bool(false)) => "False",
            ExprKind::Constant(Constant::Bool(true)) => "True",
            ExprKind::Constant(Constant::Ellipsis) => "ellipsis",
            ExprKind::Constant(_) => "literal",
            ExprKind::Compare { .. } => "comparison",
            ExprKind::IfExp { .. } => "conditional expression",
            ExprKind::NamedExpr => "named expression",
            ExprKind::Slice => "expression",
        }
    }
}
