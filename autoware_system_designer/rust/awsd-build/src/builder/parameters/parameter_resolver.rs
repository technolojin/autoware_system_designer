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

//! Substitutions of parameter values: `$(env ...)`, `$(var ...)`, `$(find-pkg-share ...)`, `$(eval ...)`.

use std::cell::{Ref, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::sync::OnceLock;

use awsd_base::common::substitutions::var_pattern;
use awsd_base::pyfmt::strip;
use awsd_base::{format_source, Error, Logger, Result, SourceLocation, Value};
use awsd_model::model::fields;
use awsd_model::parser::yaml_parser::yaml_parser;
use indexmap::{IndexMap, IndexSet};
use regex::{Captures, Regex};

use super::param_file::{flatten_parameters, node_parameter_sections};
use super::pyexpr::ast::{BinOperator, BoolOperator, CmpOperator, Constant, Expr, ExprKind, UnaryOperator};
use super::pyexpr::bigint::BigInt;
use super::pyexpr::builtins::{self, Callable, Kwargs};
use super::pyexpr::mathmodule::{self, MathFunction};
use super::pyexpr::object::{self, bytes_repr, PyValue};
use super::pyexpr::parser::parse_expression;
use super::pyexpr::{PyException, PyResult};

static LOGGER: Logger = Logger::new("autoware_system_designer.builder.parameters.parameter_resolver");

/// Bits of the widest integer an `$(eval ...)` expression may produce; a wider one is rejected, before the
/// operation when its size is predictable.
pub const MAX_EVAL_INT_BITS: u64 = 4096;
/// Items of the longest string, list or tuple an `$(eval ...)` expression may produce.
pub const MAX_EVAL_SEQUENCE_LENGTH: usize = 4096;

/// Frames the Python interpreter nests before it gives up on a recursion.
const RECURSION_LIMIT: usize = 1000;
/// Frames above the first node of an expression: the caller of the evaluation and the evaluation itself.
const FRAMES_ABOVE: usize = 2;
/// Nodes the conversion of a syntax tree to Python objects nests before it gives up.
const AST_DEPTH_LIMIT: u32 = 9997;
/// Stack of the thread an expression is read and evaluated on. The reader nests up to 6000 rules, which take
/// under 16 MiB in an unoptimized build and under 4 MiB in an optimized one.
const EVALUATION_STACK_BYTES: usize = 1 << 27;

/// The failure of a Python function called with `depth` frames below it, when the interpreter has no frame
/// left for it.
fn enter_frame(depth: usize) -> PyResult<()> {
    if FRAMES_ABOVE + depth > RECURSION_LIMIT {
        return Err(PyException::new("RecursionError", "maximum recursion depth exceeded"));
    }
    Ok(())
}

fn checked(value: PyValue) -> PyResult<PyValue> {
    match &value {
        PyValue::Int(int) if int.bit_length() > MAX_EVAL_INT_BITS => {
            return Err(PyException::value_error("integer result is too large"));
        }
        PyValue::Str(_) | PyValue::List(_) | PyValue::Tuple(_)
            if value.sequence_len().unwrap_or(0) > MAX_EVAL_SEQUENCE_LENGTH =>
        {
            return Err(PyException::value_error("sequence result is too long"));
        }
        _ => {}
    }
    Ok(value)
}

/// The `pow` of the scope; `depth` counts the frames below its own.
fn checked_pow(base: &PyValue, exponent: &PyValue, rest: &[PyValue], depth: usize) -> PyResult<PyValue> {
    if !rest.is_empty() {
        return Err(PyException::value_error("modular pow is not supported"));
    }
    let limit = BigInt::from_u64(MAX_EVAL_INT_BITS);
    let too_large = match exponent {
        PyValue::Int(value) => value.abs() > limit,
        PyValue::Float(value) => value.abs() > MAX_EVAL_INT_BITS as f64,
        _ => false,
    };
    if too_large {
        return Err(PyException::value_error("exponent is too large"));
    }
    // The test of the operand types is a Python function of its own.
    enter_frame(depth + 1)?;
    if let (PyValue::Int(base), PyValue::Int(exponent)) = (base, exponent) {
        if base.abs() > BigInt::from_u64(1) {
            let bits = BigInt::from_u64(base.bit_length()).mul(exponent);
            if bits > limit {
                return Err(PyException::value_error("integer result is too large"));
            }
        }
    }
    checked(object::binary_op(BinOperator::Pow, base, exponent)?)
}

/// `pow(*args, **kwargs)` of the scope: the arguments bound as Python binds those of
/// `_checked_pow(base, exponent, *rest)`.
pub(crate) fn call_checked_pow(args: &[PyValue], kwargs: &Kwargs) -> PyResult<PyValue> {
    call_checked_pow_at(args, kwargs, 0)
}

fn call_checked_pow_at(args: &[PyValue], kwargs: &Kwargs, depth: usize) -> PyResult<PyValue> {
    enter_frame(depth)?;
    const NAMES: [&str; 2] = ["base", "exponent"];
    let mut bound: [Option<&PyValue>; 2] = [args.first(), args.get(1)];
    let rest = args.get(2..).unwrap_or(&[]);
    for (key, value) in kwargs {
        match NAMES.iter().position(|name| name == key) {
            Some(index) if bound[index].is_some() => {
                return Err(PyException::type_error(format!(
                    "_checked_pow() got multiple values for argument '{key}'"
                )));
            }
            Some(index) => bound[index] = Some(value),
            None => {
                return Err(PyException::type_error(format!(
                    "_checked_pow() got an unexpected keyword argument '{key}'"
                )));
            }
        }
    }
    match bound {
        [Some(base), Some(exponent)] => checked_pow(base, exponent, rest, depth),
        [None, None] => Err(PyException::type_error(
            "_checked_pow() missing 2 required positional arguments: 'base' and 'exponent'",
        )),
        [base, _] => Err(PyException::type_error(format!(
            "_checked_pow() missing 1 required positional argument: '{}'",
            if base.is_none() { "base" } else { "exponent" }
        ))),
    }
}

fn checked_mod(left: &PyValue, right: &PyValue) -> PyResult<PyValue> {
    // String formatting sizes its result from the format text, e.g. "%999999999d".
    if matches!(left, PyValue::Str(_)) {
        return Err(PyException::value_error("string formatting is not supported"));
    }
    object::binary_op(BinOperator::Mod, left, right)
}

fn checked_mul(left: &PyValue, right: &PyValue, depth: usize) -> PyResult<PyValue> {
    for (sequence, count) in [(left, right), (right, left)] {
        let Some(length) = sequence.sequence_len() else {
            continue;
        };
        enter_frame(depth + 1)?;
        if let PyValue::Int(count) = count {
            if BigInt::from_u64(length as u64).mul(count) > BigInt::from_u64(MAX_EVAL_SEQUENCE_LENGTH as u64) {
                return Err(PyException::value_error("sequence result is too long"));
            }
        }
    }
    if let (Some(a), Some(b)) = (left.as_int(), right.as_int()) {
        // A product has at least the bits of its factors less one; beyond the bound of a result it is
        // not computed.
        if !a.is_zero() && !b.is_zero() && a.bit_length() + b.bit_length() > MAX_EVAL_INT_BITS + 1 {
            enter_frame(depth + 1)?;
            return Err(PyException::value_error("integer result is too large"));
        }
    }
    let product = object::binary_op(BinOperator::Mult, left, right)?;
    enter_frame(depth + 1)?;
    checked(product)
}

/// The value a name of the scope of an expression stands for.
fn safe_eval_scope(name: &str) -> Option<PyValue> {
    Some(match name {
        "math" => PyValue::Module,
        "abs" => PyValue::Function(Callable::Abs),
        "min" => PyValue::Function(Callable::Min),
        "max" => PyValue::Function(Callable::Max),
        "pow" => PyValue::Function(Callable::CheckedPow),
        "round" => PyValue::Function(Callable::Round),
        "int" => PyValue::Function(Callable::Int),
        "float" => PyValue::Function(Callable::Float),
        "str" => PyValue::Function(Callable::Str),
        "pi" => PyValue::float(std::f64::consts::PI),
        "sin" => PyValue::Function(Callable::Math(MathFunction::Sin)),
        "cos" => PyValue::Function(Callable::Math(MathFunction::Cos)),
        "tan" => PyValue::Function(Callable::Math(MathFunction::Tan)),
        "sqrt" => PyValue::Function(Callable::Math(MathFunction::Sqrt)),
        "atan2" => PyValue::Function(Callable::Math(MathFunction::Atan2)),
        _ => return None,
    })
}

/// Value of an arithmetic expression over the scope of `$(eval ...)`.
///
/// The expression is interpreted from its syntax tree: literals, the scope names, the allowed members of
/// `math`, operators, comparisons, conditionals and calls of scope functions. Any other construct, and any
/// value beyond `MAX_EVAL_INT_BITS` or `MAX_EVAL_SEQUENCE_LENGTH`, is a `ValueError`. The error is the
/// exception Python raises: a `SyntaxError` for a text that is no expression, the error of an operator or of
/// a function otherwise.
pub fn evaluate_safe_expression(expression: &str) -> std::result::Result<PyValue, PyException> {
    let source = strip(expression);
    let work = || {
        let tree = parse_expression(source)?;
        if tree.depth > AST_DEPTH_LIMIT {
            return Err(PyException::new(
                "RecursionError",
                "maximum recursion depth exceeded during ast construction",
            ));
        }
        evaluate_node(&tree, 1)
    };
    // The rules of the reader nest as deep as the expression does: they run on a stack of their own.
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(EVALUATION_STACK_BYTES)
            .spawn_scoped(scope, work)
            .map_err(|error| PyException::new("MemoryError", error.to_string()))?
            .join()
            .unwrap_or_else(|_| Err(PyException::new("MemoryError", "expression evaluation failed")))
    })
}

/// Value of a node, which is the `depth`-th of the nodes being evaluated.
fn evaluate_node(node: &Expr, depth: usize) -> PyResult<PyValue> {
    enter_frame(depth)?;
    match &node.kind {
        ExprKind::Constant(constant) => match constant {
            Constant::None => Ok(PyValue::None),
            Constant::Bool(value) => Ok(PyValue::Bool(*value)),
            Constant::Int(value) => Ok(PyValue::Int(value.clone())),
            Constant::Float(value) => Ok(PyValue::float(*value)),
            Constant::Str(value) => Ok(PyValue::str(value)),
            Constant::Ellipsis => Err(PyException::value_error("unsupported constant: Ellipsis")),
            Constant::Complex(imag) => Err(PyException::value_error(format!(
                "unsupported constant: {}",
                PyValue::Complex(0.0, *imag).repr()?
            ))),
            Constant::Bytes(bytes) => Err(PyException::value_error(format!(
                "unsupported constant: {}",
                bytes_repr(bytes)
            ))),
        },
        ExprKind::Name(id) => {
            safe_eval_scope(id).ok_or_else(|| PyException::value_error(format!("unknown name: {id}")))
        }
        ExprKind::Attribute { value, attr } => {
            if matches!(&value.kind, ExprKind::Name(id) if id == "math") {
                if let Some(member) = mathmodule::attribute(attr) {
                    return Ok(member);
                }
            }
            Err(PyException::value_error(
                "attribute access is limited to SAFE_MATH_NAMES under math",
            ))
        }
        ExprKind::BinOp { left, op, right }
            if matches!(
                op,
                BinOperator::Add
                    | BinOperator::Sub
                    | BinOperator::Mult
                    | BinOperator::Div
                    | BinOperator::FloorDiv
                    | BinOperator::Mod
                    | BinOperator::Pow
            ) =>
        {
            let left = evaluate_node(left, depth + 1)?;
            let right = evaluate_node(right, depth + 1)?;
            let result = match op {
                BinOperator::Mult => {
                    enter_frame(depth + 1)?;
                    checked_mul(&left, &right, depth + 1)?
                }
                BinOperator::Mod => {
                    enter_frame(depth + 1)?;
                    checked_mod(&left, &right)?
                }
                BinOperator::Pow => {
                    enter_frame(depth + 1)?;
                    let power = checked_pow(&left, &right, &[], depth + 1)?;
                    enter_frame(depth + 2)?;
                    power
                }
                _ => object::binary_op(*op, &left, &right)?,
            };
            enter_frame(depth + 1)?;
            checked(result)
        }
        ExprKind::UnaryOp { op, operand } if *op != UnaryOperator::Invert => {
            let operand = evaluate_node(operand, depth + 1)?;
            match op {
                UnaryOperator::UAdd => object::positive(&operand),
                UnaryOperator::USub => object::negative(&operand),
                _ => Ok(PyValue::Bool(!operand.truthy())),
            }
        }
        ExprKind::BoolOp { op, values } => {
            let mut result = PyValue::None;
            for value in values {
                result = evaluate_node(value, depth + 1)?;
                if (*op == BoolOperator::And) != result.truthy() {
                    return Ok(result);
                }
            }
            Ok(result)
        }
        ExprKind::Compare { left, ops, comparators } => {
            let mut left = evaluate_node(left, depth + 1)?;
            for (op, comparator) in ops.iter().zip(comparators) {
                if matches!(
                    op,
                    CmpOperator::Is | CmpOperator::IsNot | CmpOperator::In | CmpOperator::NotIn
                ) {
                    return Err(PyException::value_error(format!(
                        "unsupported comparison: {}",
                        op.name()
                    )));
                }
                let right = evaluate_node(comparator, depth + 1)?;
                if !object::rich_compare(*op, &left, &right)? {
                    return Ok(PyValue::Bool(false));
                }
                left = right;
            }
            Ok(PyValue::Bool(true))
        }
        ExprKind::IfExp { test, body, orelse } => {
            if evaluate_node(test, depth + 1)?.truthy() {
                evaluate_node(body, depth + 1)
            } else {
                evaluate_node(orelse, depth + 1)
            }
        }
        ExprKind::List(elts) => {
            let mut items = Vec::with_capacity(elts.len());
            for element in elts {
                items.push(evaluate_node(element, depth + 1)?);
            }
            Ok(PyValue::list(items))
        }
        ExprKind::Tuple(elts) => {
            // The elements are evaluated by a generator, a frame of its own.
            enter_frame(depth + 1)?;
            let mut items = Vec::with_capacity(elts.len());
            for element in elts {
                items.push(evaluate_node(element, depth + 2)?);
            }
            Ok(PyValue::tuple(items))
        }
        ExprKind::Call { func, args, keywords }
            if matches!(&func.kind, ExprKind::Name(_) | ExprKind::Attribute { .. }) =>
        {
            let func = evaluate_node(func, depth + 1)?;
            let mut values = Vec::with_capacity(args.len());
            for arg in args {
                values.push(evaluate_node(arg, depth + 1)?);
            }
            enter_frame(depth + 1)?;
            if keywords.iter().any(|keyword| keyword.arg.is_none()) {
                return Err(PyException::value_error("keyword unpacking is not supported"));
            }
            let mut kwargs = Kwargs::new();
            for keyword in keywords {
                let value = evaluate_node(&keyword.value, depth + 1)?;
                kwargs.insert(keyword.arg.clone().unwrap_or_default(), value);
            }
            let result = match func {
                PyValue::Function(Callable::CheckedPow) => call_checked_pow_at(&values, &kwargs, depth + 1)?,
                func => builtins::call(&func, &values, &kwargs)?,
            };
            checked(result)
        }
        other => Err(PyException::value_error(format!(
            "unsupported expression element: {}",
            other.class_name()
        ))),
    }
}

/// `$(env <name> [<default>])`; white space is what Python's `\s` matches.
fn env_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(r"\$\(env[\s\x1c-\x1f]+([^()$\s\x1c-\x1f]+)(?:[\s\x1c-\x1f]+([^()$]*?))?[\s\x1c-\x1f]*\)")
            .expect("pattern")
    })
}

fn pkgshare_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| Regex::new(r"\$\(find-pkg-share[\s\x1c-\x1f]+([^)]+)\)").expect("pattern"))
}

/// The key of a mapping from a design value: a list or a mapping cannot be one.
fn hashable(value: &Value) -> Result<()> {
    match value {
        Value::List(_) | Value::Map(_) => Err(Error::unexpected_class(
            "TypeError",
            format!("unhashable type: '{}'", value.py_type_name()),
        )),
        _ => Ok(()),
    }
}

/// Named values of a list of `{name, value}` entries; an entry without a name or a value is passed over.
fn named_values(variables: &Value) -> Result<IndexMap<Value, String>> {
    let mut named = IndexMap::new();
    for param in fields::iterate(variables)? {
        let name = fields::get_or_null(&param, "name")?;
        let value = fields::get_or_null(&param, "value")?;
        if name.truthy() && !value.is_null() {
            hashable(name)?;
            named.insert(name.clone(), value.py_str());
        }
    }
    Ok(named)
}

/// Resolves ROS-specific substitutions in parameters to make the designer ROS-independent.
///
/// Handles:
/// 1. `$(env ENV_VAR [default])` -> environment variable value; left for launch when unset
/// 2. `$(var variable_name)` -> resolved variable value; a declared system argument stays as a launch-time
///    `$(var ...)` reference
/// 3. `$(find-pkg-share package_name)` -> absolute package path
/// 4. `$(eval expression)` -> evaluated python expression (e.g., `$(eval 1 + 2)`)
/// 5. Nested substitutions: `$(find-pkg-share $(var vehicle_model)_description)`
///
/// Resolution order: environment variables first, then variables, then find-pkg-share commands, then eval.
#[derive(Debug)]
pub struct ParameterResolver {
    variable_map: RefCell<IndexMap<Value, String>>,
    package_paths: IndexMap<String, String>,
    /// System arguments resolved by ros2 launch; shared by copies along with the record of undefined
    /// references, which the deployment build reports once per system mode.
    argument_names: Rc<RefCell<IndexSet<String>>>,
    undefined_variables: Rc<RefCell<IndexMap<String, Vec<String>>>>,
    /// Values holding `$(command ...)`, by source location; shared by copies.
    command_uses: Rc<RefCell<IndexMap<String, String>>>,
    /// Optional location context for improved warning messages.
    source_context: RefCell<Option<SourceLocation>>,
}

impl ParameterResolver {
    /// Initialize resolver with deployment parameters and package paths.
    ///
    /// `variables` are the variables of the deployment, a list of `{name, value}` entries; `package_paths`
    /// maps a package name to its absolute path.
    pub fn new(variables: &Value, package_paths: &IndexMap<String, String>) -> Result<ParameterResolver> {
        Ok(ParameterResolver {
            variable_map: RefCell::new(named_values(variables)?),
            package_paths: package_paths.clone(),
            argument_names: Rc::default(),
            undefined_variables: Rc::default(),
            command_uses: Rc::default(),
            source_context: RefCell::new(None),
        })
    }

    /// Create a shallow copy of the resolver with independent variable map.
    pub fn copy(&self) -> ParameterResolver {
        ParameterResolver {
            variable_map: RefCell::new(self.variable_map.borrow().clone()),
            package_paths: self.package_paths.clone(),
            argument_names: Rc::clone(&self.argument_names),
            undefined_variables: Rc::clone(&self.undefined_variables),
            command_uses: Rc::clone(&self.command_uses),
            source_context: RefCell::new(None),
        }
    }

    /// Variables by name, each with the text of its value.
    pub fn variable_map(&self) -> Ref<'_, IndexMap<Value, String>> {
        self.variable_map.borrow()
    }

    /// Sets a variable, as an assignment to an entry of the variable map does.
    pub fn set_variable(&self, name: impl Into<Value>, value: impl Into<String>) {
        self.variable_map.borrow_mut().insert(name.into(), value.into());
    }

    /// Absolute path of each known package.
    pub fn package_paths(&self) -> &IndexMap<String, String> {
        &self.package_paths
    }

    /// Declared system argument names, in the order declared.
    pub fn argument_names(&self) -> Vec<String> {
        self.argument_names.borrow().iter().cloned().collect()
    }

    /// Locations of the references to each variable that is neither a system variable nor a system argument.
    pub fn undefined_variables(&self) -> IndexMap<String, Vec<String>> {
        self.undefined_variables.borrow().clone()
    }

    /// Values holding `$(command ...)`, by source location.
    pub fn command_uses(&self) -> IndexMap<String, String> {
        self.command_uses.borrow().clone()
    }

    /// Declare system argument names, left for ros2 launch to resolve.
    pub fn declare_arguments<S: AsRef<str>>(&self, names: &[S]) {
        let mut argument_names = self.argument_names.borrow_mut();
        for name in names {
            if !name.as_ref().is_empty() {
                argument_names.insert(name.as_ref().to_string());
            }
        }
    }

    fn source_suffix(&self) -> String {
        format_source(self.source_context.borrow().as_ref())
    }

    /// Resolve all substitutions in a string.
    pub fn resolve_string(&self, input_string: &str, source: Option<&SourceLocation>) -> String {
        if input_string.is_empty() {
            return String::new();
        }

        let prev_source = self.source_context.borrow().clone();
        if let Some(source) = source {
            *self.source_context.borrow_mut() = Some(source.clone());
        }

        if input_string.contains("$(command") {
            let location = self.source_suffix();
            let location = strip(&location);
            let key = if location.is_empty() { input_string } else { location };
            self.command_uses
                .borrow_mut()
                .entry(key.to_string())
                .or_insert_with(|| input_string.to_string());
        }

        let mut result = input_string.to_string();
        // Prevent infinite loops from circular references
        let max_iterations = 10;
        let mut iteration = 0;

        while iteration < max_iterations {
            // Track if any substitutions were made this iteration
            let original_result = result.clone();

            // First resolve environment variables (they might be used in other substitutions)
            result = env_pattern()
                .replace_all(&result, |caps: &Captures| self.resolve_env_match(caps))
                .into_owned();

            // Then resolve variables (they might be used in find-pkg-share)
            result = var_pattern()
                .replace_all(&result, |caps: &Captures| self.resolve_var_match(caps))
                .into_owned();

            // Then resolve find-pkg-share commands
            result = pkgshare_pattern()
                .replace_all(&result, |caps: &Captures| self.resolve_pkgshare_match(caps))
                .into_owned();

            // Then resolve eval commands (last step to ensure all variables are resolved)
            result = self.resolve_eval_substitutions(&result);

            // If no changes were made, we're done
            if result == original_result {
                break;
            }

            iteration += 1;
        }

        if iteration >= max_iterations {
            LOGGER.warning(format!(
                "Possible circular reference in parameter resolution: {input_string}{}",
                self.source_suffix()
            ));
        }

        *self.source_context.borrow_mut() = prev_source;
        result
    }

    /// Resolve a single `$(env ENV_VAR [default])` match.
    ///
    /// An unset variable with a default stays as written: the launcher applies the default, so the launch
    /// environment can still set the variable.
    fn resolve_env_match(&self, caps: &Captures) -> String {
        let env_var = &caps[1];
        if let Some(env_value) = std::env::var_os(env_var) {
            return env_value.to_string_lossy().into_owned();
        }
        if caps.get(2).is_none() {
            LOGGER.warning(format!(
                "Environment variable not set: $(env {env_var}){}",
                self.source_suffix()
            ));
        }
        caps[0].to_string()
    }

    /// Resolve a single `$(var variable_name)` match.
    fn resolve_var_match(&self, caps: &Captures) -> String {
        let var_name = &caps[1];
        if let Some(value) = self.variable_map.borrow().get(var_name) {
            return value.clone();
        }
        if self.argument_names.borrow().contains(var_name) {
            return caps[0].to_string();
        }

        let location = self.source_suffix();
        let mut undefined = self.undefined_variables.borrow_mut();
        let locations = undefined.entry(var_name.to_string()).or_default();
        if !locations.contains(&location) {
            LOGGER.warning(format!(
                "Undefined variable: $(var {var_name}) is neither a system variable nor a system argument{location}"
            ));
            locations.push(location);
        }
        caps[0].to_string()
    }

    /// Resolve a single `$(find-pkg-share package_name)` match.
    fn resolve_pkgshare_match(&self, caps: &Captures) -> String {
        let package_expr = strip(&caps[1]);

        // Handle nested environment variables and variables in package name
        let resolved_package = env_pattern().replace_all(package_expr, |caps: &Captures| self.resolve_env_match(caps));
        let resolved_package =
            var_pattern().replace_all(&resolved_package, |caps: &Captures| self.resolve_var_match(caps));

        if let Some(path) = self.package_paths.get(resolved_package.as_ref()) {
            return path.clone();
        }
        if !resolved_package.contains("$(") {
            // A name holding a launch argument is left for ros2 launch to resolve.
            LOGGER.warning(format!(
                "Package not found in manifest: $(find-pkg-share {resolved_package}){}",
                self.source_suffix()
            ));
        }
        caps[0].to_string()
    }

    /// Resolve `$(eval ...)` expressions.
    ///
    /// Nested eval expressions are not supported (eval inside eval). However, `$(var ...)` and `$(env ...)`
    /// can be inside `$(eval ...)`.
    fn resolve_eval_substitutions(&self, text: &str) -> String {
        const OPENING: &str = "$(eval ";
        if !text.contains(OPENING) {
            return text.to_string();
        }

        let mut result = String::new();
        let mut current_idx = 0;

        while let Some(found) = text[current_idx..].find(OPENING) {
            let start_idx = current_idx + found;
            result.push_str(&text[current_idx..start_idx]);

            // Search for balanced closing parenthesis
            let mut balance = 1;
            let content_idx = start_idx + OPENING.len();
            let mut closure = None;
            for (offset, byte) in text.as_bytes()[content_idx..].iter().enumerate() {
                match byte {
                    b'(' => balance += 1,
                    b')' => {
                        balance -= 1;
                        if balance == 0 {
                            closure = Some(content_idx + offset);
                            break;
                        }
                    }
                    _ => {}
                }
            }

            match closure {
                Some(scan_idx) => {
                    // Extract content inside $(eval ...)
                    result.push_str(&self.evaluate_expression(&text[content_idx..scan_idx]));
                    current_idx = scan_idx + 1;
                }
                None => {
                    LOGGER.warning(format!(
                        "Unbalanced parentheses in eval substitution: {}{}",
                        &text[start_idx..],
                        self.source_suffix()
                    ));
                    // Stop processing as we can't determine where this eval ends
                    result.push_str(&text[start_idx..]);
                    return result;
                }
            }
        }
        result.push_str(&text[current_idx..]);
        result
    }

    /// Evaluate an `$(eval ...)` expression; the original text stands when it cannot be evaluated.
    fn evaluate_expression(&self, expression: &str) -> String {
        let expression = strip(expression);

        if expression.contains('$') {
            return format!("$(eval {expression})");
        }

        match evaluate_safe_expression(expression).and_then(|value| value.to_str()) {
            Ok(text) => text,
            Err(error) => {
                LOGGER.warning(format!(
                    "Failed to evaluate expression '$(eval {expression})': {error}{}",
                    self.source_suffix()
                ));
                format!("$(eval {expression})")
            }
        }
    }

    /// Resolve substitutions in a parameter file path.
    pub fn resolve_parameter_file_path(&self, file_path: &str, source: Option<&SourceLocation>) -> String {
        self.resolve_string(file_path, source)
    }

    /// Resolve substitutions in a parameter value: a string, and the strings a list or a mapping holds.
    pub fn resolve_parameter_value(&self, param_value: &Value, source: Option<&SourceLocation>) -> Value {
        match param_value {
            Value::Str(text) => Value::Str(self.resolve_string(text, source)),
            Value::List(items) => Value::List(
                items
                    .iter()
                    .map(|item| self.resolve_parameter_value(item, source))
                    .collect(),
            ),
            Value::Map(map) => Value::Map(
                map.iter()
                    .map(|(key, value)| (key.clone(), self.resolve_parameter_value(value, source)))
                    .collect(),
            ),
            // Non-string values (int, float, bool) don't need resolution
            other => other.clone(),
        }
    }

    /// Adds a default of the system unless a variable of that name is set to a non-empty text.
    fn set_default(&self, name: &Value, value: &str) -> bool {
        let mut variable_map = self.variable_map.borrow_mut();
        if variable_map.get(name).map_or(true, String::is_empty) {
            variable_map.insert(name.clone(), value.to_string());
            true
        } else {
            false
        }
    }

    /// Load system variables into the resolver, respecting existing overrides.
    ///
    /// System variables act as defaults. If a variable is already defined (e.g. from deployment), it will
    /// NOT be overwritten by the system variable unless the deployment variable is empty.
    pub fn load_system_variables(&self, variables: &Value) -> Result<()> {
        if !variables.truthy() {
            return Ok(());
        }

        // Add system variables if not in map OR if existing map value is empty (prioritize non-empty)
        for (k, v) in named_values(variables)? {
            if self.set_default(&k, &v) {
                LOGGER.debug(format!("Added/Updated system variable default: {k}={v}"));
            } else {
                LOGGER.debug(format!(
                    "System variable '{k}' overridden by non-empty deployment variable"
                ));
            }
        }
        Ok(())
    }

    /// Load variables from system variable files: a list of entries with `name` (prefix) and `value` (file
    /// path).
    ///
    /// Returns the paths of the files read.
    pub fn load_system_variable_files(&self, variable_files: &Value) -> Result<Vec<String>> {
        let mut read_files: Vec<String> = Vec::new();
        if !variable_files.truthy() {
            return Ok(read_files);
        }

        let mut variables_to_add: IndexMap<Value, String> = IndexMap::new();

        for file_entry in fields::iterate(variable_files)? {
            let prefix = fields::get_or_null(&file_entry, "name")?;
            let file_path = fields::get_or_null(&file_entry, "value")?;

            if !prefix.truthy() || !file_path.truthy() {
                LOGGER.warning(format!(
                    "Skipping invalid system variable file entry: {file_entry}{}",
                    self.source_suffix()
                ));
                continue;
            }

            let Value::Str(file_path) = file_path else {
                return Err(fields::PyError::attribute(file_path, "startswith").into());
            };
            let resolved_path = self.resolve_string(file_path, None);

            if resolved_path.starts_with('$') {
                LOGGER.warning(format!(
                    "Could not resolve path for system variable file: {file_path}{}",
                    self.source_suffix()
                ));
                continue;
            }

            if !Path::new(&resolved_path).exists() {
                LOGGER.warning(format!(
                    "System variable file not found: {resolved_path}{}",
                    self.source_suffix()
                ));
                continue;
            }

            let prefix = prefix.py_str();
            let mut load = || -> Result<()> {
                let data = yaml_parser().load_config(&resolved_path)?;
                read_files.push(resolved_path.clone());
                if !data.truthy() {
                    return Ok(());
                }
                for params in node_parameter_sections(&data) {
                    for (name, value) in flatten_parameters(params, &prefix, ".") {
                        variables_to_add.insert(name, value.py_str());
                    }
                }
                Ok(())
            };
            if let Err(error) = load() {
                LOGGER.warning(format!(
                    "Failed to load system variable file {resolved_path}: {error}{}",
                    self.source_suffix()
                ));
            }
        }

        // Update resolver with new variables if they don't exist or if existing is empty
        for (k, v) in variables_to_add {
            if self.set_default(&k, &v) {
                LOGGER.debug(format!("Added/Updated system variable file parameter default: {k}={v}"));
            }
        }
        Ok(read_files)
    }
}
