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

//! Declared compute units and communication domains of a resolved system and their binding rules.

use awsd_base::{format_source, Error, Logger, Result, SourceLocation, Value};
use awsd_model::model::config::{SystemConfig, COMPUTE_UNIT_NAME_PATTERN};
use awsd_model::model::serde::{self, Dump};
use awsd_schema::issue::SchemaIssue;
use awsd_schema::system_checks::{communication_domain_issues, compute_unit_issues};
use indexmap::IndexMap;

static LOGGER: Logger = Logger::new("autoware_system_designer.builder.compute_units");

/// Declared unit names in declaration order; empty when the system declares none.
pub fn compute_unit_names(system_config: &SystemConfig) -> Vec<String> {
    let units = system_config.compute_units.as_deref().unwrap_or(&[]);
    units.iter().map(|unit| unit.name.clone()).collect()
}

/// Export records of the declared units, each in its domain or the default one.
///
/// With `with_domain_id`, a unit in a domain with an identifier carries it as `domain_id`.
pub fn compute_unit_records(system_config: &SystemConfig, with_domain_id: bool) -> Vec<Value> {
    let domains = system_config.communication_domains.as_deref().unwrap_or(&[]);
    let ids: IndexMap<&str, Option<i64>> = domains.iter().map(|domain| (domain.name.as_str(), domain.id)).collect();
    let default = default_communication_domain(system_config);
    let mut records = Vec::new();
    for unit in system_config.compute_units.as_deref().unwrap_or(&[]) {
        let domain = unit
            .communication_domain
            .clone()
            .filter(|domain| !domain.is_empty())
            .or_else(|| default.clone());
        let mut placed = unit.clone();
        placed.communication_domain = domain.clone();
        let mut record = serde::dump(&placed);
        let id = domain.as_deref().and_then(|domain| ids.get(domain).copied().flatten());
        if let (true, Some(id), Some(fields)) = (with_domain_id, id, record.as_map_mut()) {
            fields.insert("domain_id", id);
        }
        records.push(record);
    }
    records
}

/// Export records of the units of a deployment: each unit a mode declares, as the first mode declaring it
/// does.
pub fn deployment_compute_unit_records<'a>(mode_configs: impl IntoIterator<Item = &'a SystemConfig>) -> Vec<Value> {
    let mut records: IndexMap<Value, Value> = IndexMap::new();
    for mode_config in mode_configs {
        for record in compute_unit_records(mode_config, true) {
            let name = record.get("name").cloned().unwrap_or(Value::Null);
            records.entry(name).or_insert(record);
        }
    }
    records.into_values().collect()
}

/// Export records of the declared communication domains.
pub fn communication_domain_records(system_config: &SystemConfig) -> Vec<Value> {
    declared_records(system_config.communication_domains.as_deref())
}

/// Fail on the first issue of a resolved system, located in its design file.
pub fn raise_first_issue(system_config: &SystemConfig, issues: &[SchemaIssue]) -> Result<()> {
    match issues.first() {
        Some(issue) => {
            let src = source_from_config(system_config, issue.yaml_path.as_deref());
            Err(Error::validation(format!(
                "{}{}",
                issue.message,
                format_source(Some(&src))
            )))
        }
        None => Ok(()),
    }
}

/// Location of a JSON pointer in the design file of a system.
fn source_from_config(system_config: &SystemConfig, yaml_path: Option<&str>) -> SourceLocation {
    SourceLocation::of(
        system_config.source_map.as_ref(),
        Some(&system_config.file_path),
        yaml_path,
    )
}

/// Typed declarations of a system as the YAML data the system rules read.
pub fn declared_records<T: Dump>(entries: Option<&[T]>) -> Vec<Value> {
    entries.unwrap_or(&[]).iter().map(serde::dump).collect()
}

/// Communication domain rules on the resolved config, like the component binding check.
pub fn check_communication_domains(system_config: &SystemConfig) -> Result<()> {
    let domains = Value::List(declared_records(system_config.communication_domains.as_deref()));
    let units = Value::List(declared_records(system_config.compute_units.as_deref()));
    let issues = communication_domain_issues(Some(&domains), Some(&units))?;
    raise_first_issue(system_config, &issues)
}

/// Domain of a unit declaring none: the declared domain of the lowest identifier, else the first declared.
pub fn default_communication_domain(system_config: &SystemConfig) -> Option<String> {
    let domains = system_config.communication_domains.as_deref().unwrap_or(&[]);
    let mut lowest: Option<(i64, &str)> = None;
    for domain in domains {
        if let Some(id) = domain.id {
            if lowest.map_or(true, |(lowest_id, _)| id < lowest_id) {
                lowest = Some((id, &domain.name));
            }
        }
    }
    match lowest {
        Some((_, name)) => Some(name.to_string()),
        None => domains.first().map(|domain| domain.name.clone()),
    }
}

/// Place each unit declaring no communication domain in the default one, once the system declares any.
///
/// Returns the units placed there, with the default domain.
pub fn apply_default_communication_domain(system_config: &mut SystemConfig) -> IndexMap<String, String> {
    let mut defaulted = IndexMap::new();
    let Some(default) = default_communication_domain(system_config) else {
        return defaulted;
    };
    let Some(units) = system_config.compute_units.as_mut() else {
        return defaulted;
    };
    for unit in units.iter() {
        if unit.communication_domain.is_none() {
            defaulted.insert(unit.name.clone(), default.clone());
        }
    }
    // A unit named like one placed in the default domain is placed there with it.
    for unit in units.iter_mut() {
        if defaulted.contains_key(&unit.name) {
            unit.communication_domain = Some(default.clone());
        }
    }
    defaulted
}

/// Warn of each unit running in the default communication domain without declaring it.
pub fn warn_default_communication_domains(defaulted: &IndexMap<String, String>) {
    for (unit, domain) in defaulted {
        LOGGER.warning(format!(
            "Compute unit '{unit}' declares no communication domain; it runs in the default communication domain \
             '{domain}'"
        ));
    }
}

/// Whether a unit name matches `COMPUTE_UNIT_NAME_PATTERN` as `re.match` applies it: the end of the pattern
/// also stands before a final line break.
fn is_compute_unit_name(name: &str) -> bool {
    let name = name.strip_suffix('\n').unwrap_or(name);
    let mut chars = name.chars();
    chars.next().is_some_and(|first| first.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// Once a system declares compute units, their names are valid and unique and each component binds to one.
///
/// Runs on the resolved config (base, variant and mode merged), so a variant or mode override cannot
/// introduce a component on an undeclared unit.
pub fn check_component_compute_units(system_config: &SystemConfig) -> Result<()> {
    let declared = compute_unit_names(system_config);
    if declared.is_empty() {
        return Ok(());
    }

    for (idx, name) in declared.iter().enumerate() {
        if !is_compute_unit_name(name) {
            let src = source_from_config(system_config, Some(&format!("/compute_units/{idx}/name")));
            return Err(Error::validation(format!(
                "Invalid compute unit name '{name}'; expected {COMPUTE_UNIT_NAME_PATTERN}{}",
                format_source(Some(&src))
            )));
        }
    }

    let units = Value::List(declared_records(system_config.compute_units.as_deref()));
    let components = Value::List(declared_records(system_config.components.as_deref()));
    let issues = compute_unit_issues(Some(&units), &[("/components".to_string(), Some(&components))]);
    raise_first_issue(system_config, &issues)
}
