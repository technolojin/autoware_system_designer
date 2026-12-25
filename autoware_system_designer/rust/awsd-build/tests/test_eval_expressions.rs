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

//! Expressions of `$(eval ...)`: what is computed, what is rejected and what is left as written.

use awsd_base::{vlist, vmap};
use awsd_build::builder::parameters::parameter_resolver::{evaluate_safe_expression, ParameterResolver};
use indexmap::IndexMap;

fn resolver() -> ParameterResolver {
    ParameterResolver::new(&vlist![vmap! {"name" => "scale", "value" => 4i64}], &IndexMap::new()).expect("resolver")
}

fn resolve(text: &str) -> String {
    resolver().resolve_string(text, None)
}

/// Type and `repr` of the value of an expression.
fn value(expression: &str) -> (&'static str, String) {
    let value = evaluate_safe_expression(expression).expect("value");
    (value.type_name(), value.repr().expect("repr"))
}

fn rejected(expression: &str) -> String {
    let error = evaluate_safe_expression(expression).expect_err(expression);
    assert_eq!(error.class, "ValueError", "{expression}: {error}");
    error.message
}

#[test]
fn test_arithmetic_and_math_functions() {
    assert_eq!(resolve("$(eval 1 + 2 * 3)"), "7");
    assert_eq!(resolve("$(eval round(sin(pi / 2), 3))"), "1.0");
    assert_eq!(resolve("$(eval math.floor(2.7))"), "2");
    assert_eq!(resolve("$(eval max(1, 5) - min(2, 3))"), "3");
    assert_eq!(resolve("$(eval 2 ** 3 if 1 < 2 else 0)"), "8");
    assert_eq!(resolve("$(eval [1, 2])"), "[1, 2]");
}

#[test]
fn test_variables_resolve_inside_eval() {
    assert_eq!(resolve("$(eval $(var scale) * 2.5)"), "10.0");
}

#[test]
fn test_unsupported_constructs_are_rejected() {
    for expression in [
        "__import__('os')",
        "open('x')",
        "'abc'.upper()",
        "math.__name__",
        "(lambda: 1)()",
        "[1][0]",
        "str(1).__class__",
        "max(*[1, 2])",
        "0 if 1 > 2 else exit()",
    ] {
        rejected(expression);
        let text = format!("$(eval {expression})");
        assert_eq!(resolve(&text), text);
    }
}

#[test]
fn test_unbounded_results_are_rejected() {
    for expression in [
        "9 ** 9 ** 9 ** 9",
        "2 ** 100000",
        "pow(2, 10 ** 10)",
        "'x' * 10 ** 8",
        "[1] * 10 ** 8",
        "10 ** 1000 * 10 ** 1000",
        "math.factorial(10 ** 9)",
        "int('9' * 4096) + 1",
    ] {
        rejected(expression);
    }
}

#[test]
fn test_bounded_results_are_computed() {
    assert_eq!(value("2 ** 64"), ("int", "18446744073709551616".to_string()));
    assert_eq!(value("'ab' * 3"), ("str", "'ababab'".to_string()));
    assert_eq!(value("math.gcd(12, 18)"), ("int", "6".to_string()));
}

#[test]
fn test_syntax_errors_leave_text_unchanged() {
    assert_eq!(resolve("$(eval 1 +)"), "$(eval 1 +)");
}

#[test]
fn test_string_formatting_is_rejected() {
    for expression in ["'%999999999d' % 1", "'%s' % 'a'", "'%*d' % (999999999, 1)"] {
        assert!(rejected(expression).contains("string formatting"), "{expression}");
    }
}

#[test]
fn test_numeric_modulo_still_evaluates() {
    assert_eq!(value("7 % 3"), ("int", "1".to_string()));
    assert_eq!(value("7.5 % 2"), ("float", "1.5".to_string()));
}

#[test]
fn a_failure_is_the_exception_of_the_interpreter() {
    let failure = |expression: &str| {
        let error = evaluate_safe_expression(expression).expect_err(expression);
        format!("{}: {}", error.class, error.message)
    };
    assert_eq!(failure("1 +"), "SyntaxError: invalid syntax (<unknown>, line 1)");
    assert_eq!(failure("(1"), "SyntaxError: '(' was never closed (<unknown>, line 1)");
    assert_eq!(failure("1 / 0"), "ZeroDivisionError: division by zero");
    assert_eq!(failure("1.0 // 0"), "ZeroDivisionError: float floor division by zero");
    assert_eq!(
        failure("'a' + 1"),
        "TypeError: can only concatenate str (not \"int\") to str"
    );
    assert_eq!(failure("math.sqrt(-1)"), "ValueError: math domain error");
    assert_eq!(failure("2.0 ** 5000"), "ValueError: exponent is too large");
    assert_eq!(
        failure("10.0 ** 400"),
        "OverflowError: (34, 'Numerical result out of range')"
    );
    assert_eq!(failure("x + 1"), "ValueError: unknown name: x");
    assert_eq!(failure("1 is 1"), "ValueError: unsupported comparison: Is");
    assert_eq!(failure("~1"), "ValueError: unsupported expression element: UnaryOp");
    assert_eq!(failure("abs(**{})"), "ValueError: keyword unpacking is not supported");
    assert_eq!(failure("1j"), "ValueError: unsupported constant: 1j");
    assert_eq!(
        failure("pow(2)"),
        "TypeError: _checked_pow() missing 1 required positional argument: 'exponent'"
    );
    assert_eq!(
        failure(&"-".repeat(1200)),
        "SyntaxError: invalid syntax (<unknown>, line 1)"
    );
    assert_eq!(
        failure(&format!("{}1", "-".repeat(1200))),
        "RecursionError: maximum recursion depth exceeded"
    );
    assert_eq!(
        failure(&format!("{}1", "-".repeat(6000))),
        "MemoryError: Parser stack overflowed - Python source too complex to parse"
    );
    assert_eq!(
        failure(&format!("{}1{}", "(".repeat(201), ")".repeat(201))),
        "SyntaxError: too many nested parentheses (<unknown>, line 1)"
    );
}

#[test]
fn values_print_as_the_interpreter_prints_them() {
    let text = |expression: &str| resolve(&format!("$(eval {expression})"));
    assert_eq!(text("1 / 3"), "0.3333333333333333");
    assert_eq!(text("1e16"), "1e+16");
    assert_eq!(text("-0.0"), "-0.0");
    assert_eq!(text("1e999"), "inf");
    assert_eq!(text("1e999 - 1e999"), "nan");
    assert_eq!(text("7 // -2"), "-4");
    assert_eq!(text("-7 % 3"), "2");
    assert_eq!(text("7.0 // 2"), "3.0");
    assert_eq!(text("2 ** -1"), "0.5");
    assert_eq!(text("True + True"), "2");
    assert_eq!(text("not 0"), "True");
    assert_eq!(text("0 or 'x'"), "x");
    assert_eq!(text("1 < 2 < 3"), "True");
    assert_eq!(text("None"), "None");
    assert_eq!(text("('a', 1.0)"), "('a', 1.0)");
    assert_eq!(text("round(2.5)"), "2");
    assert_eq!(text("round(2.675, 2)"), "2.67");
    assert_eq!(text("int('0x1f', 16)"), "31");
    assert_eq!(text("float('1e3')"), "1000.0");
    assert_eq!(text("str(10 ** 20)"), "100000000000000000000");
    assert_eq!(text("2 ** 2048 > 0"), "True");
    assert_eq!(text("2 ** 2049 > 0"), "$(eval 2 ** 2049 > 0)");
    assert_eq!(text("math.hypot(3, 4)"), "5.0");
}
