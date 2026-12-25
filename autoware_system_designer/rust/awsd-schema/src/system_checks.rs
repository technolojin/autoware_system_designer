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

//! Cross-field rules of the compute units, communication domains and domain bridges of a system.
//!
//! The rules read the declarations as YAML data, so one implementation serves a design file as written and a
//! resolved system: every function returns the issues it finds, each with the path of the value in the system.
//! A function fails where the data cannot be read at all: a name that is a list or a mapping where names are
//! looked up.

use awsd_base::{Error, Map, Result, Value};

use crate::issue::SchemaIssue;

pub const KIND_ONBOARD: &str = "onboard";

static NULL: Value = Value::Null;

/// `entry.get(key)`: null for a missing key.
fn get<'a>(entry: &'a Map, key: &str) -> &'a Value {
    entry.get(key).unwrap_or(&NULL)
}

/// `entry.get(key, "")`.
fn get_or_empty(entry: &Map, key: &str) -> Value {
    entry.get(key).cloned().unwrap_or_else(|| Value::from(""))
}

/// A value used as a key of a lookup has to be a scalar, as a key of a Python dict is hashable.
fn hashable(value: &Value) -> Result<()> {
    match value {
        Value::List(_) | Value::Map(_) => Err(Error::unexpected_class(
            "TypeError",
            format!("unhashable type: '{}'", value.py_type_name()),
        )),
        _ => Ok(()),
    }
}

/// `first != second` of a name an entry holds and the name a lookup gave back, which may be that very name.
///
/// Python compares a list or a mapping with itself as equal whatever it holds; a float that is not a number
/// differs even from itself.
fn differ(first: &Value, second: &Value) -> bool {
    if std::ptr::eq(first, second) {
        matches!(first, Value::Float(number) if number.is_nan())
    } else {
        first != second
    }
}

fn repr(values: &[Value]) -> String {
    Value::List(values.to_vec()).py_repr()
}

/// Mapping entries of a declared list with their index; anything else is left to the schema.
fn entries(value: Option<&Value>) -> Vec<(usize, &Map)> {
    match value {
        Some(Value::List(items)) => items
            .iter()
            .enumerate()
            .filter_map(|(idx, entry)| entry.as_map().map(|entry| (idx, entry)))
            .collect(),
        _ => Vec::new(),
    }
}

fn names(value: Option<&Value>) -> Vec<Value> {
    entries(value)
        .into_iter()
        .map(|(_, entry)| get(entry, "name").clone())
        .collect()
}

fn duplicate_names(value: Option<&Value>, what: &str, base_path: &str) -> Vec<SchemaIssue> {
    let mut issues = Vec::new();
    let mut seen: Vec<&Value> = Vec::new();
    for (idx, entry) in entries(value) {
        let name = get(entry, "name");
        if seen.contains(&name) {
            issues.push(SchemaIssue::new(
                format!("Duplicate {what} '{name}'"),
                format!("{base_path}/{idx}/name"),
            ));
        }
        seen.push(name);
    }
    issues
}

/// Entries of a declared list by name, in the order declared; the last entry of a name holds it.
fn by_name(value: Option<&Value>) -> Result<Vec<(&Value, &Map)>> {
    let mut named: Vec<(&Value, &Map)> = Vec::new();
    for (_, entry) in entries(value) {
        let name = get(entry, "name");
        hashable(name)?;
        match named.iter_mut().find(|(other, _)| *other == name) {
            Some(slot) => slot.1 = entry,
            None => named.push((name, entry)),
        }
    }
    Ok(named)
}

fn lookup<'a>(named: &[(&'a Value, &'a Map)], name: &Value) -> Option<&'a Map> {
    named.iter().find(|(other, _)| *other == name).map(|(_, entry)| *entry)
}

fn keys(named: &[(&Value, &Map)]) -> String {
    repr(&named.iter().map(|(name, _)| (*name).clone()).collect::<Vec<Value>>())
}

/// Declared compute units are unique and every component binds to one.
///
/// `component_sections` holds each component list to check with its path. A system declaring no unit has none
/// to bind to and is not checked.
pub fn compute_unit_issues(
    compute_units: Option<&Value>,
    component_sections: &[(String, Option<&Value>)],
) -> Vec<SchemaIssue> {
    let declared = names(compute_units);
    if declared.is_empty() {
        return Vec::new();
    }
    let mut issues = duplicate_names(compute_units, "compute unit", "/compute_units");
    for (base_path, components) in component_sections {
        for (idx, component) in entries(*components) {
            let unit = get(component, "compute_unit");
            if declared.contains(unit) {
                continue;
            }
            let name = get(component, "name");
            let message = if unit.is_null() {
                format!(
                    "Component '{name}' has no compute_unit; declared compute units: {}",
                    repr(&declared)
                )
            } else {
                format!(
                    "Component '{name}' references undeclared compute unit '{unit}'; declared compute units: {}",
                    repr(&declared)
                )
            };
            issues.push(SchemaIssue::new(message, format!("{base_path}/{idx}/compute_unit")));
        }
    }
    issues
}

/// Declared domains are unique in name, identifier and prefix, and each unit's domain is a declared one.
pub fn communication_domain_issues(
    communication_domains: Option<&Value>,
    compute_units: Option<&Value>,
) -> Result<Vec<SchemaIssue>> {
    let mut issues = duplicate_names(communication_domains, "communication domain", "/communication_domains");
    let names = names(communication_domains);
    for (key, what, quote) in [("id", "identifier", ""), ("prefix", "prefix", "'")] {
        let mut owners: Vec<(&Value, &Value)> = Vec::new();
        for (idx, domain) in entries(communication_domains) {
            let value = get(domain, key);
            if value.is_null() || value.as_str() == Some("") {
                continue;
            }
            hashable(value)?;
            let name = get(domain, "name");
            let other = match owners.iter().find(|(owned, _)| *owned == value) {
                Some((_, owner)) => *owner,
                None => {
                    owners.push((value, name));
                    name
                }
            };
            if differ(other, name) {
                issues.push(SchemaIssue::new(
                    format!("Communication domains '{other}' and '{name}' share the {what} {quote}{value}{quote}"),
                    format!("/communication_domains/{idx}/{key}"),
                ));
            }
        }
    }
    for (idx, unit) in entries(compute_units) {
        let domain = get(unit, "communication_domain");
        if !domain.is_null() && !names.contains(domain) {
            issues.push(SchemaIssue::new(
                format!(
                    "Compute unit '{}' references undeclared communication domain '{domain}'; \
                     declared communication domains: {}",
                    get(unit, "name"),
                    repr(&names)
                ),
                format!("/compute_units/{idx}/communication_domain"),
            ));
        }
    }
    Ok(issues)
}

/// Pairs of domains bridges join so far, each with the name of the bridge that joined it first.
type Joined<'a> = Vec<((&'a Value, &'a Value), &'a Value)>;

/// First defect in the domains a bridge joins.
fn bridge_domain_issue<'a>(
    bridge: &'a Map,
    domains: &[(&'a Value, &'a Map)],
    joined: &mut Joined<'a>,
) -> Result<Option<String>> {
    let Some(Value::List(joins)) = bridge.get("domains") else {
        return Ok(None);
    };
    let [first, second] = joins.as_slice() else {
        return Ok(Some(format!(
            "joins {}; a bridge joins two different communication domains",
            repr(joins)
        )));
    };
    if first == second {
        return Ok(Some(format!(
            "joins {}; a bridge joins two different communication domains",
            repr(joins)
        )));
    }
    let mut undeclared = Vec::new();
    for domain in joins {
        hashable(domain)?;
        if lookup(domains, domain).is_none() {
            undeclared.push(domain.clone());
        }
    }
    if !undeclared.is_empty() {
        return Ok(Some(format!(
            "references undeclared communication domain(s) {}; declared communication domains: {}",
            repr(&undeclared),
            keys(domains)
        )));
    }
    let name = get(bridge, "name");
    let same_pair =
        |pair: &(&Value, &Value)| (pair.0 == first && pair.1 == second) || (pair.0 == second && pair.1 == first);
    let other = match joined.iter().find(|(pair, _)| same_pair(pair)) {
        Some((_, owner)) => *owner,
        None => {
            joined.push(((first, second), name));
            name
        }
    };
    if differ(other, name) {
        return Ok(Some(format!(
            "joins {}, which domain bridge '{other}' joins already",
            repr(joins)
        )));
    }
    let declared = |domain: &Value, key: &str| lookup(domains, domain).map_or(&NULL, |entry| get(entry, key));
    let without_id: Vec<Value> = joins
        .iter()
        .filter(|domain| declared(domain, "id").is_null())
        .cloned()
        .collect();
    if !without_id.is_empty() {
        return Ok(Some(format!(
            "joins {}, declared without an identifier; a bridged communication domain needs an 'id'",
            repr(&without_id)
        )));
    }
    let without_prefix: Vec<Value> = joins
        .iter()
        .filter(|domain| !declared(domain, "prefix").truthy())
        .cloned()
        .collect();
    if !without_prefix.is_empty() {
        return Ok(Some(format!(
            "joins {}, declared without a prefix; \
             a bridged communication domain needs a 'prefix' for its names in the other domain",
            repr(&without_prefix)
        )));
    }
    Ok(None)
}

/// Defect in the compute unit a bridge runs on.
fn bridge_unit_issue(bridge: &Map, units: &[(&Value, &Map)]) -> Result<Option<String>> {
    let name = get(bridge, "compute_unit");
    if name.is_null() {
        return Ok(None);
    }
    hashable(name)?;
    let Some(unit) = lookup(units, name) else {
        return Ok(Some(format!(
            "references undeclared compute unit '{name}'; declared compute units: {}",
            keys(units)
        )));
    };
    let kind = unit.get("kind").cloned().unwrap_or_else(|| Value::from(KIND_ONBOARD));
    if kind.as_str() != Some(KIND_ONBOARD) {
        return Ok(Some(format!(
            "runs on the {kind} compute unit '{name}', which gets no launcher"
        )));
    }
    Ok(None)
}

/// First contradicting rename of a bridge, with its field.
fn bridge_rename_issue(bridge: &Map) -> Result<Option<(String, String)>> {
    let joins = bridge.get("domains").map_or(&[][..], Value::items);
    let shared = bridge.get("shared_names").map_or(&[][..], Value::items);
    let mut seen: Vec<(Value, Value)> = Vec::new();
    for (idx, rename) in entries(bridge.get("renames")) {
        let (origin, name) = (get_or_empty(rename, "from"), get_or_empty(rename, "name"));
        let field = format!("renames/{idx}");
        if !joins.contains(&origin) {
            return Ok(Some((
                format!("renames '{name}' from '{origin}', which it does not join"),
                field,
            )));
        }
        hashable(&origin)?;
        hashable(&name)?;
        if seen
            .iter()
            .any(|(seen_origin, seen_name)| *seen_origin == origin && *seen_name == name)
        {
            return Ok(Some((format!("renames '{name}' from '{origin}' twice"), field)));
        }
        if shared.contains(&name) {
            return Ok(Some((
                format!("renames '{name}', which it also shares under one name"),
                field,
            )));
        }
        seen.push((origin, name));
    }
    Ok(None)
}

/// Each declared bridge is unique, runs on a declared onboard unit and joins two declared domains alone.
///
/// Both domains carry an identifier, by which the bridge process enters them, and a prefix. With `bridge_types`
/// the type of each bridge is one of them.
pub fn domain_bridge_issues(
    domain_bridges: Option<&Value>,
    communication_domains: Option<&Value>,
    compute_units: Option<&Value>,
    bridge_types: Option<&[String]>,
) -> Result<Vec<SchemaIssue>> {
    let mut issues = duplicate_names(domain_bridges, "domain bridge", "/domain_bridges");
    let domains = by_name(communication_domains)?;
    let units = by_name(compute_units)?;
    let types = bridge_types.map(|types| {
        let mut types = types.to_vec();
        types.sort();
        types
    });
    let mut joined: Joined = Vec::new();
    for (idx, bridge) in entries(domain_bridges) {
        let mut found: Vec<(String, String)> = Vec::new();
        if let Some(types) = &types {
            let bridge_type = get(bridge, "type");
            if !bridge_type
                .as_str()
                .map_or(false, |name| types.iter().any(|known| known == name))
            {
                found.push((
                    format!(
                        "uses unsupported type '{bridge_type}'. Supported types: {}",
                        types.join(", ")
                    ),
                    "type".to_string(),
                ));
            }
        }
        let domain_issue = bridge_domain_issue(bridge, &domains, &mut joined)?;
        let has_domain_issue = domain_issue.is_some();
        if let Some(domain_issue) = domain_issue {
            found.push((domain_issue, "domains".to_string()));
        }
        if let Some(unit_issue) = bridge_unit_issue(bridge, &units)? {
            found.push((unit_issue, "compute_unit".to_string()));
        }
        if let Some(rename_issue) = bridge_rename_issue(bridge)? {
            if !has_domain_issue {
                found.push(rename_issue);
            }
        }
        let name = get(bridge, "name");
        issues.extend(found.into_iter().map(|(message, field)| {
            SchemaIssue::new(
                format!("Domain bridge '{name}' {message}"),
                format!("/domain_bridges/{idx}/{field}"),
            )
        }));
    }
    Ok(issues)
}
