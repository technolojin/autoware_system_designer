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

//! The expressions of `$(eval ...)`: a parser of the subset of Python expressions the evaluator of the
//! parameter resolver accepts, and the values, operators and functions of the Python interpreter that such an
//! expression reaches.
//!
//! The subset: the literals `None`, `True`, `False`, integers, floats and strings; names; attributes;
//! `+ - * / // % **`; unary `+ - not`; `and`, `or`; chains of `== != < <= > >=`; `a if b else c`; lists;
//! tuples; parentheses; calls with positional and keyword arguments. White space, comments and line joining
//! are those of Python. Any other construct is refused when it is read; see [`parser`].

pub(crate) mod ast;
pub(crate) mod bigint;
pub(crate) mod builtins;
pub(crate) mod mathmodule;
pub(crate) mod object;
pub(crate) mod parser;
mod unicode;
mod unicode_tables;

pub use object::PyValue;

/// A raised Python exception: the name of its class and `str(exception)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PyException {
    pub class: &'static str,
    pub message: String,
}

/// A value or the exception raised in place of it.
pub(crate) type PyResult<T> = Result<T, PyException>;

impl PyException {
    /// An exception of a class with a message.
    pub(crate) fn new(class: &'static str, message: impl Into<String>) -> Self {
        PyException {
            class,
            message: message.into(),
        }
    }

    /// A `TypeError`.
    pub(crate) fn type_error(message: impl Into<String>) -> Self {
        PyException::new("TypeError", message)
    }

    /// A `ValueError`.
    pub(crate) fn value_error(message: impl Into<String>) -> Self {
        PyException::new("ValueError", message)
    }

    /// An `OverflowError`.
    pub(crate) fn overflow_error(message: impl Into<String>) -> Self {
        PyException::new("OverflowError", message)
    }

    /// A `ZeroDivisionError`.
    pub(crate) fn zero_division(message: impl Into<String>) -> Self {
        PyException::new("ZeroDivisionError", message)
    }
}

impl std::fmt::Display for PyException {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
