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

//! Renders templates for comparison with the Python renderer.
//!
//! Reads one JSON object per line from standard input, `{"template": name, "context": {...}}` with an optional
//! `"dir"` holding the template instead of the bundled ones, and writes one per line to standard output:
//! `{"output": text}` or `{"error": message}`.

use std::io::{self, BufRead, Write};

use awsd_base::json::{self, JsonStyle};
use awsd_base::{vmap, Value};
use awsd_export::common::template_renderer::TemplateRenderer;

fn main() {
    let renderer = TemplateRenderer::new();
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());
    for line in stdin.lock().lines() {
        let line = line.expect("line of standard input");
        if line.trim().is_empty() {
            continue;
        }
        let answer = match json::loads_python(&line) {
            Err(error) => vmap! {"error" => format!("no JSON: {error}")},
            Ok(request) => {
                let template = request.get_str("template").unwrap_or_default();
                let context = request.get("context").cloned().unwrap_or(Value::Null);
                let rendered = match request.get_str("dir") {
                    Some(directory) => {
                        TemplateRenderer::with_template_dirs(&[directory]).render_template(template, &context)
                    }
                    None => renderer.render_template(template, &context),
                };
                match rendered {
                    Ok(text) => vmap! {"output" => text},
                    Err(error) => vmap! {"error" => error.message.clone()},
                }
            }
        };
        writeln!(out, "{}", json::dumps(&answer, JsonStyle::Compact)).expect("standard output");
    }
}
