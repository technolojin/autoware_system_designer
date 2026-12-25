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

//! The template filter that writes the value of a launch parameter marks a string YAML would misread as text.

use awsd_base::{vmap, Value};
use awsd_export::common::template_renderer::TemplateRenderer;

#[test]
fn test_param_value_filter_marks_text() {
    let directory = std::env::temp_dir().join(format!("awsd-param-value-filter-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("param.xml.jinja2"),
        "<param {{ p | launch_param_value }}/>",
    )
    .unwrap();
    let renderer = TemplateRenderer::with_template_dirs(&[directory.to_str().unwrap()]);
    let render = |value: Value, data_type: Value| {
        let context = vmap! {"p" => vmap! {"value" => value, "type" => data_type}};
        renderer.render_template("param.xml.jinja2", &context).unwrap()
    };
    let rendered = [
        render("012".into(), "string".into()),
        render("base_link".into(), "string".into()),
        render("{a: 1}".into(), "string".into()),
        render("$(var x)".into(), Value::Null),
        render("{a: $(var x)}".into(), "string".into()),
        render(0.5.into(), "double".into()),
    ];
    std::fs::remove_dir_all(&directory).unwrap();
    assert_eq!(
        rendered,
        [
            r#"<param value="012" type="str"/>"#,
            r#"<param value="base_link"/>"#,
            r#"<param value="{a: 1}" type="str"/>"#,
            r#"<param value="$(var x)"/>"#,
            r#"<param value="{a: $(var x)}" type="str"/>"#,
            r#"<param value="0.5"/>"#,
        ]
    );
}
