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

//! What the renderer escapes in a launch file and writes into a parameter set, and how it prints values.

use awsd_base::yaml::{self, Flavor};
use awsd_base::{vlist, vmap, Value};
use awsd_export::common::template_renderer::{launch_file_namespace, launch_file_scoped, TemplateRenderer};

/// Text of an XML attribute as a parser gives it.
fn unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&#34;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

/// Value of an attribute of the first element that starts with `element_start`.
fn attribute(xml: &str, element_start: &str, name: &str) -> Option<String> {
    let element = &xml[xml.find(element_start)?..];
    let element = &element[..element.find('>')?];
    let start = element.find(&format!(" {name}=\""))? + name.len() + 3;
    let end = element[start..].find('"')? + start;
    Some(unescape(&element[start..end]))
}

#[test]
fn test_launch_xml_attributes_are_escaped() {
    let value = "a\"<b>&c'd";
    let xml = TemplateRenderer::new()
        .render_template(
            "node_launcher.xml.jinja2",
            &vmap! {
                "node_name" => "n",
                "inputs" => vlist![vmap!{"name" => "in<", "remap_from" => "~/input/in<"}],
                "outputs" => Value::List(vec![]),
                "param_files" => Value::List(vec![]),
                "param_values" => vlist![vmap!{"name" => "p", "default_value" => value}],
                "launch_state" => "node",
                "package_name" => "pkg",
                "executable_name" => "exe",
                "node_output" => "screen",
            },
        )
        .unwrap();
    assert!(
        xml.contains("<arg name=\"p\" default=\"a&#34;&lt;b&gt;&amp;c&#39;d\"/>"),
        "{xml}"
    );
    assert_eq!(attribute(&xml, "<arg name=\"p\"", "default").as_deref(), Some(value));
    assert!(xml.contains("<arg name=\"input/in&lt;\" default=\"in&lt;\"/>"), "{xml}");
    assert_eq!(attribute(&xml, "<remap ", "from").as_deref(), Some("~/input/in<"));
}

#[test]
fn test_parameter_set_values_read_back_as_their_type() {
    let values = vlist![
        vmap! {"name" => "flag_text", "type" => "string", "value" => "true"},
        vmap! {"name" => "mapping_text", "type" => "string", "value" => "a: b # c"},
        vmap! {"name" => "lines", "type" => "string", "value" => "l1\nl2"},
        vmap! {"name" => "line_items", "type" => "string_array", "value" => vlist!["a\nb", "c"]},
        vmap! {"name" => "gain", "type" => "double", "value" => 1e-05},
        vmap! {"name" => "scales", "type" => "double_array", "value" => vlist![1i64, 2i64]},
        vmap! {"name" => "untyped", "type" => Value::Null, "value" => "$(var map_path)/x"},
    ];
    let text = TemplateRenderer::new()
        .render_template(
            "parameter_set.yaml.jinja2",
            &vmap! {
                "name" => "Probe",
                "parameters" => vlist![vmap!{"node" => "/probe", "parameter_files" => vmap!{}, "parameters" => values}],
            },
        )
        .unwrap();
    let document = yaml::load(&text, Flavor::Safe).unwrap();
    let read = document.get("parameters").unwrap().items()[0]
        .get("param_values")
        .unwrap();
    let summary: Vec<String> = read
        .items()
        .iter()
        .map(|v| {
            let data_type = v.get("type").cloned().unwrap_or(Value::Null);
            format!(
                "{} {} {}",
                v.get("name").unwrap(),
                data_type.py_repr(),
                v.get("value").unwrap().py_repr()
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            "flag_text 'string' 'true'",
            "mapping_text 'string' 'a: b # c'",
            "lines 'string' 'l1\\nl2'",
            "line_items 'string_array' ['a\\nb', 'c']",
            "gain 'double' 1e-05",
            "scales 'double_array' [1.0, 2.0]",
            "untyped None '$(var map_path)/x'",
        ]
    );
    let value_lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("value:"))
        .collect();
    let reread: Vec<Value> = value_lines
        .iter()
        .map(|line| yaml::load(line, Flavor::Safe).unwrap().get("value").unwrap().clone())
        .collect();
    let expected: Vec<Value> = read.items().iter().map(|v| v.get("value").unwrap().clone()).collect();
    assert_eq!(reread, expected);
}

#[test]
fn launch_values_are_written_through_the_filters() {
    let rendered = TemplateRenderer::new()
        .render_template(
            "launch_nodes.xml.jinja2",
            &vmap! {
                "forward_args" => Value::List(vec![]),
                "nodes" => vlist![vmap!{
                    "node_path" => "/n", "launch_state" => "single_node", "package" => "p", "executable" => "e",
                    "name" => "n", "namespace" => Value::Null, "node_output" => "screen",
                    "ports" => Value::List(vec![]),
                    "param_values" => vlist![
                        vmap!{"name" => "s", "value" => "null", "type" => Value::Null, "parameter_type" => "default"},
                        vmap!{"name" => "t", "value" => "012", "type" => "string", "parameter_type" => "override"},
                        vmap!{"name" => "u", "value" => "$(var x)", "type" => "string", "parameter_type" => "mode",
                              "allow_substs" => false},
                    ],
                }],
            },
        )
        .unwrap();
    assert!(
        rendered.contains("<param name=\"s\" value=\"&#39;null&#39;\"/>"),
        "{rendered}"
    );
    assert!(
        rendered.contains("<param name=\"t\" value=\"012\" type=\"str\"/>"),
        "{rendered}"
    );
    assert!(
        rendered.contains("<param name=\"u\" value=\"\\$(var x)\" type=\"str\"/>"),
        "{rendered}"
    );
}

#[test]
fn values_print_as_python_prints_them() {
    let text = TemplateRenderer::new()
        .render_template(
            "deployment_variant_wrapper.launch.xml.jinja2",
            &vmap! {
                "deploy_name" => Value::Null,
                "mode_key" => true,
                "compute_unit" => 1e-05,
                "arguments" => vlist![
                    vmap!{"name" => "list", "value" => vlist!["a<", 1i64, 1.0, Value::Null, false]},
                    vmap!{"name" => "map", "value" => vmap!{"k" => "it's", "n" => vmap!{}}},
                    vmap!{"name" => "missing"},
                ],
                "base_launcher_path" => "/p",
            },
        )
        .unwrap();
    assert!(
        text.contains("<!-- Deploy: None / Mode: True / Compute Unit: 1e-05 -->"),
        "{text}"
    );
    assert!(
        text.contains("<arg name=\"list\" default=\"[&#39;a&lt;&#39;, 1, 1.0, None, False]\"/>"),
        "{text}"
    );
    assert!(
        text.contains("<arg name=\"map\" default=\"{&#39;k&#39;: &#34;it&#39;s&#34;, &#39;n&#39;: {}}\"/>"),
        "{text}"
    );
    assert!(text.contains("<arg name=\"missing\" default=\"\"/>"), "{text}");
}

#[test]
fn a_null_is_no_list_to_run_over() {
    let error = TemplateRenderer::new()
        .render_template(
            "deployment_variant_wrapper.launch.xml.jinja2",
            &vmap! {"arguments" => Value::Null, "base_launcher_path" => "/p"},
        )
        .unwrap_err();
    assert_eq!(error.message, "'NoneType' object is not iterable");
    let error = TemplateRenderer::new()
        .render_template("absent.jinja2", &vmap! {})
        .unwrap_err();
    assert_eq!(error.message, "absent.jinja2");
}

#[test]
fn included_launch_files_are_pushed_and_scoped_by_their_node() {
    let node = |namespace: Value, package: &str| vmap! {"namespace" => namespace, "package" => package};
    assert_eq!(
        launch_file_namespace(&node("/a/b".into(), "pkg")),
        Some(&Value::from("/a/b"))
    );
    for none in [Value::Null, "".into(), "/".into()] {
        assert_eq!(launch_file_namespace(&node(none, "pkg")), None);
    }
    assert_eq!(
        launch_file_namespace(&node("/a".into(), "autoware_global_parameter_loader")),
        None
    );
    assert_eq!(launch_file_namespace(&vmap! {"package" => "pkg"}), None);
    assert!(launch_file_scoped(&node("/a".into(), "pkg")));
    assert!(!launch_file_scoped(&node(
        "/a".into(),
        "autoware_global_parameter_loader"
    )));
}
