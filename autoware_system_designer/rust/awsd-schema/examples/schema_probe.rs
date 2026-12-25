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

//! Probe of the schema checks for comparison with the Python builder.
//!
//! Reads one JSON request per line from stdin and writes one JSON answer per line:
//! `{"op": "validate", "entity_type": ..., "data": ...}` gives the issues of the schema and of every semantic
//! check, `{"op": "custom", "schema": ..., "data": ...}` those of a given schema, `system_checks` those of the
//! rules of compute units, communication domains and domain bridges (with `bridge_types` if given),
//! `parse_version`, `check_version` and `resolve` the results of the format version functions.
//!
//! JSON holds no key that is not a string and no float that is not finite; a request spells them as text
//! starting with U+0001: `\u{1}i:1`, `\u{1}f:1.5`, `\u{1}b:true`, `\u{1}n` as a key, `\u{1}f:nan` as a value.

use std::io::{self, BufRead, Write};

use awsd_base::json::{self, JsonStyle};
use awsd_base::{pyfmt, Map, Value};
use awsd_schema::json_schema_loader::resolve_schema_version;
use awsd_schema::system_checks::{communication_domain_issues, compute_unit_issues, domain_bridge_issues};
use awsd_schema::{
    check_format_version, get_semantic_checks, parse_format_version, validate_against_schema, SchemaIssue,
};

fn tagged(text: &str) -> Option<Value> {
    let body = text.strip_prefix('\u{1}')?;
    if body == "n" {
        return Some(Value::Null);
    }
    let (kind, rest) = body.split_once(':')?;
    match kind {
        "i" => pyfmt::parse_int(rest).map(Value::Int),
        "f" => pyfmt::parse_float(rest).map(Value::Float),
        "b" => Some(Value::Bool(rest == "true")),
        _ => None,
    }
}

fn decode(value: Value) -> Value {
    match value {
        Value::Str(text) => tagged(&text).filter(Value::is_float).unwrap_or(Value::Str(text)),
        Value::List(items) => Value::List(items.into_iter().map(decode).collect()),
        Value::Map(map) => {
            let mut decoded = Map::new();
            for (key, item) in map {
                let key = key.as_str().and_then(tagged).unwrap_or(key);
                decoded.insert(key, decode(item));
            }
            Value::Map(decoded)
        }
        other => other,
    }
}

fn issues_json(issues: &[SchemaIssue]) -> Value {
    Value::List(
        issues
            .iter()
            .map(|issue| {
                Value::List(vec![
                    Value::from(issue.message.clone()),
                    Value::from(issue.yaml_path.clone()),
                ])
            })
            .collect(),
    )
}

fn answer(request: &Value) -> Value {
    let op = request.get_str("op").unwrap_or_default();
    let mut out = Map::new();
    match op {
        "validate" => {
            let entity_type = request.get_str("entity_type").unwrap_or_default();
            let data = decode(request.get("data").cloned().unwrap_or(Value::Null));
            let format_version = data.get("autoware_system_design_format");
            out.insert(
                "schema",
                issues_json(&validate_against_schema(&data, Some(entity_type), format_version, None)),
            );
            let mut checks = Vec::new();
            if let Some(config) = data.as_map() {
                for check in get_semantic_checks(entity_type) {
                    checks.push(match check(config) {
                        Ok(issues) => issues_json(&issues),
                        Err(error) => {
                            let mut failure = Map::new();
                            failure.insert("error", error.message.clone());
                            Value::Map(failure)
                        }
                    });
                }
            }
            out.insert("checks", Value::List(checks));
        }
        "custom" => {
            let data = decode(request.get("data").cloned().unwrap_or(Value::Null));
            let issues = validate_against_schema(&data, None, None, request.get("schema"));
            out.insert("schema", issues_json(&issues));
        }
        "system_checks" => {
            let data = decode(request.get("data").cloned().unwrap_or(Value::Null));
            let bridge_types: Option<Vec<String>> = request
                .get("bridge_types")
                .map(|types| types.items().iter().map(Value::py_str).collect());
            let sections = [("/components".to_string(), data.get("components"))];
            let failure = |error: Box<awsd_base::Error>| {
                let mut failure = Map::new();
                failure.insert("error", error.message.clone());
                Value::Map(failure)
            };
            out.insert(
                "compute_units",
                issues_json(&compute_unit_issues(data.get("compute_units"), &sections)),
            );
            out.insert(
                "communication_domains",
                communication_domain_issues(data.get("communication_domains"), data.get("compute_units"))
                    .map_or_else(failure, |issues| issues_json(&issues)),
            );
            out.insert(
                "domain_bridges",
                domain_bridge_issues(
                    data.get("domain_bridges"),
                    data.get("communication_domains"),
                    data.get("compute_units"),
                    bridge_types.as_deref(),
                )
                .map_or_else(failure, |issues| issues_json(&issues)),
            );
        }
        "parse_version" => {
            let raw = decode(request.get("raw").cloned().unwrap_or(Value::Null));
            match parse_format_version(&raw) {
                Ok(version) => out.insert("ok", version.to_string()),
                Err(error) => out.insert("err", error.message.clone()),
            };
        }
        "check_version" => {
            let raw = request.get("raw").cloned().map(decode);
            let result = check_format_version(raw.as_ref());
            out.insert("compatible", result.compatible);
            out.insert("newer", result.newer);
            out.insert("message", result.message);
            out.insert("file_version", result.file_version.map(|version| version.to_string()));
            out.insert(
                "supported_version",
                result.supported_version.map(|version| version.to_string()),
            );
        }
        "resolve" => {
            let entity_type = request.get_str("entity_type").unwrap_or_default();
            let version = request.get_str("version").unwrap_or_default();
            out.insert("resolved", resolve_schema_version(entity_type, version));
        }
        other => {
            out.insert("error", format!("unknown op '{other}'"));
        }
    }
    Value::Map(out)
}

fn main() -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let reply = match json::loads(&line) {
            Ok(request) => answer(&request),
            Err(error) => {
                let mut failure = Map::new();
                failure.insert("error", format!("request is no JSON: {error}"));
                Value::Map(failure)
            }
        };
        writeln!(out, "{}", json::dumps(&reply, JsonStyle::Default))?;
    }
    Ok(())
}
