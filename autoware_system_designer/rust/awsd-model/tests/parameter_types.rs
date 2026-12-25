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

//! Types of parameter values: an untyped text is read as launch reads it, a declared string stays as written.

use awsd_base::common::parameter_types::read_untyped_text;
use awsd_base::Value;
use awsd_model::model::parameters::Parameter;

const YAML_MISREAD: [&str; 10] = [
    "123",
    "off",
    "1.10",
    "012",
    "1:30",
    "2026-01-02",
    "null",
    "",
    "[a, b]",
    "it's: x",
];

#[test]
fn test_untyped_text_is_read_as_launch_reads_it() {
    let text = |text: &str| Value::from(text);
    let cases = [
        ("true", Value::Bool(true), Some("bool")),
        ("off", Value::Bool(false), Some("bool")),
        ("-1.1", Value::Float(-1.1), Some("double")),
        ("012", Value::Int(10), Some("int")),
        ("base_link", text("base_link"), Some("string")),
        ("", text(""), Some("string")),
        ("null", text("null"), Some("string")),
        ("$(var x)", text("$(var x)"), None),
        ("${input a}", text("${input a}"), None),
        ("[a, b]", text("[a, b]"), None),
        ("{a: \"\"}", text("{a: \"\"}"), Some("string")),
        ("{a: $(var x)}", text("{a: $(var x)}"), Some("string")),
        ("a: ${input b}", text("a: ${input b}"), Some("string")),
        ("[a, $(var x)]", text("[a, $(var x)]"), None),
        (
            "$(eval \"{'a': 1}['$(var k)']\")",
            text("$(eval \"{'a': 1}['$(var k)']\")"),
            None,
        ),
        ("${input a: b}", text("${input a: b}"), None),
        (
            "{d: 2024-13-01, u: $(var u)}",
            text("{d: 2024-13-01, u: $(var u)}"),
            Some("string"),
        ),
        ("[2024-02-30, $(var x)]", text("[2024-02-30, $(var x)]"), None),
        ("2024-13-01", text("2024-13-01"), Some("string")),
    ];
    for (written, value, data_type) in cases {
        assert_eq!(read_untyped_text(written), (value.clone(), data_type), "{written:?}");
        let param = Parameter::new("p", Value::from(written), &Value::Null);
        assert_eq!(
            (param.value, param.data_type.as_deref()),
            (value, data_type),
            "{written:?}"
        );
    }
}

#[test]
fn test_declared_string_is_not_rewritten() {
    for text in YAML_MISREAD.into_iter().chain(["1e-3", "true"]) {
        let param = Parameter::new("p", Value::from(text), &Value::from("string"));
        assert_eq!(
            (param.value, param.data_type.as_deref()),
            (Value::from(text), Some("string")),
            "{text:?}"
        );
    }
}

#[test]
fn test_untyped_exponent_text_is_a_float() {
    assert_eq!(read_untyped_text("1e-3"), (Value::Float(0.001), Some("double")));
    assert_eq!(read_untyped_text("1.5e3"), (Value::Float(1500.0), Some("double")));
    assert_eq!(read_untyped_text("v1e5"), (Value::from("v1e5"), Some("string")));
    let param = Parameter::new("p", Value::from("1e-3"), &Value::from("string"));
    assert_eq!(
        (param.value, param.data_type.as_deref()),
        (Value::from("1e-3"), Some("string"))
    );
}
