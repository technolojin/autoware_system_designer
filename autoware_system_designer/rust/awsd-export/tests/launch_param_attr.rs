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

//! Text of a parameter value in a launch file attribute, and the template filter that writes it.

use awsd_base::common::parameter_types::to_launch_param_attr;
use awsd_base::yaml::{self, Flavor};
use awsd_base::{vlist, vmap, Value};
use awsd_export::common::template_renderer::TemplateRenderer;

fn safe_load(text: &str) -> Value {
    yaml::load(text, Flavor::Safe).unwrap()
}

fn attr(value: impl Into<Value>) -> String {
    to_launch_param_attr(&value.into(), None)
}

#[test]
fn test_null_like_strings_stay_strings() {
    for text in ["null", "Null", "NULL", "~", ""] {
        assert_eq!(safe_load(&attr(text)), Value::from(text));
    }
}

#[test]
fn test_plain_strings_pass_through() {
    assert_eq!(attr("general_vehicle_tracker"), "general_vehicle_tracker");
    assert_eq!(
        attr("$(var map_path)/pointcloud_map.pcd"),
        "$(var map_path)/pointcloud_map.pcd"
    );
}

#[test]
fn test_string_with_quotes_is_escaped() {
    assert_eq!(safe_load(&attr("it's null")), Value::from("it's null"));
}

#[test]
fn test_scalars_read_back_as_the_same_value() {
    assert_eq!(attr(true), "true");
    assert_eq!(attr(false), "false");
    assert_eq!(attr(0.5), "0.5");
    assert_eq!(attr(3i64), "3");
}

#[test]
fn test_floats_are_lossless_decimals() {
    for value in [
        1e-05,
        1e-20,
        1e22,
        1.0,
        -0.0,
        0.1,
        123_456_789.123_456_79,
        5e-324,
        1.7976931348623157e308,
    ] {
        let text = attr(value);
        assert!(!text.to_lowercase().contains('e'), "{text}");
        assert_eq!(safe_load(&text), Value::Float(value), "{text}");
    }
}

#[test]
fn test_non_finite_floats_use_yaml_spelling() {
    assert_eq!(attr(f64::INFINITY), ".inf");
    assert_eq!(attr(f64::NEG_INFINITY), "-.inf");
    assert_eq!(attr(f64::NAN), ".nan");
}

#[test]
fn test_lists_roundtrip_through_yaml() {
    let values = [
        vlist!["a", "b"],
        vlist!["null"],
        vlist![1i64, 2i64],
        vlist![0.1, 0.2],
        vlist!["with, comma"],
    ];
    for value in values {
        let text = attr(value.clone());
        assert!(!text.contains('\n'), "{text}");
        assert_eq!(safe_load(&text), value);
    }
}

#[test]
fn test_template_filter_is_registered() {
    let directory = std::env::temp_dir().join(format!("awsd-launch-param-attr-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("values.txt.jinja2"),
        "{% for value in values %}{{ value | launch_param_attr }}\n{% endfor %}",
    )
    .unwrap();
    let values = vlist![
        "null",
        "it's null",
        1e-05,
        true,
        vlist!["a", 1i64],
        "$(var x)",
        Value::Null
    ];
    let rendered = TemplateRenderer::with_template_dirs(&[directory.to_str().unwrap()])
        .render_template("values.txt.jinja2", &vmap! {"values" => values.clone()})
        .unwrap();
    std::fs::remove_dir_all(&directory).unwrap();
    let expected: Vec<String> = values
        .items()
        .iter()
        .map(|value| to_launch_param_attr(value, None))
        .collect();
    assert_eq!(rendered, format!("{}\n", expected.join("\n")));
}
