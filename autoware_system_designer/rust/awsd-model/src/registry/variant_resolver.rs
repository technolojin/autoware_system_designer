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

//! Resolution of a variant: the removals and overrides of its design applied to a copy of its base.
//!
//! A section of a configuration is either the list a design file holds or a list of records. An override item
//! of a list of records that is no mapping cannot be read into a record: the resolution completes without it
//! and then fails with the fault the first reader of the item had.

use std::collections::BTreeSet;

use awsd_base::{vmap, Error, ErrorKind, Logger, Map, Result, Value};
use indexmap::IndexMap;

use crate::model::config::{
    component_parameter_sets, debug_level_value, entry_keys, CommunicationDomain, Component, ComputeUnit, Config,
    DomainBridge, EeArchitectureConfig, ModuleConfig, NodeConfig, RemapEntry, SystemConfig, REFERENCE_FIELDS,
};
use crate::model::domain::{ParameterFileDefinition, ParameterValueDefinition, PortDefinition};
use crate::model::fields::{self, FieldAccess, PyError};
use crate::parser::data_parser::hashable;
use crate::registry::connection_resolver::filter_connections_by_removed_entities;

#[allow(dead_code)]
static LOGGER: Logger = Logger::new("autoware_system_designer.registry.variant_resolver");

const NULL: &Value = &Value::Null;

/// Record the package declaring each reference entry and mode block `variant` takes from `parent`.
///
/// The entries of `override_config` are declared by `own_package`, the package of the variant by default.
pub fn inherit_reference_packages(
    variant: &mut Config,
    parent: &Config,
    override_config: &Value,
    own_package: Option<&str>,
) -> Result<()> {
    let own_package: Option<String> = own_package
        .filter(|package| !package.is_empty())
        .map(str::to_string)
        .or_else(|| variant.package.clone());
    variant.reference_packages = IndexMap::new();
    for (field_name, key_field) in REFERENCE_FIELDS {
        let own_keys = entry_keys(fields::get_or_null(override_config, field_name)?, field_name)?;
        if key_field.is_none() {
            inherit_listed_packages(variant, parent, field_name, own_keys.len(), own_package.as_deref())?;
            continue;
        }
        for key in parent.entry_keys(field_name)? {
            let package = parent.declaring_package(field_name, hashable(&key)?);
            variant.set_declaring_package(field_name, key, package.as_deref());
        }
        for key in own_keys {
            hashable(&key)?;
            variant.set_declaring_package(field_name, key, own_package.as_deref());
        }
    }
    if let Value::Map(mode_configs) = parent.mode_configs() {
        for mode_name in mode_configs.keys() {
            let overridden = match override_config {
                Value::Map(override_config) => override_config.contains(mode_name),
                other => fields::contains(other, &mode_name.py_str())?,
            };
            if !overridden {
                let package = parent.declaring_package("mode_configs", mode_name);
                variant.set_declaring_package("mode_configs", mode_name.clone(), package.as_deref());
            }
        }
    }
    Ok(())
}

/// Declaring packages of a list keyed by position: the entries left of `parent`, then the `own_count` entries of
/// the variant. A removal drops every entry of a value, so the entries left keep their order.
fn inherit_listed_packages(
    variant: &mut Config,
    parent: &Config,
    field_name: &str,
    own_count: usize,
    own_package: Option<&str>,
) -> Result<()> {
    let entries = component_parameter_sets(&vmap! {field_name => variant.parameter_sets().clone()})?;
    // `entries[:len(entries) - own_count]`, where a negative end counts from the end of the list.
    let inherited_count = if own_count <= entries.len() {
        entries.len() - own_count
    } else {
        (2 * entries.len()).saturating_sub(own_count)
    };
    let inherited = &entries[..inherited_count];
    let mut packages: Vec<Option<String>> =
        component_parameter_sets(&vmap! {field_name => parent.parameter_sets().clone()})?
            .iter()
            .enumerate()
            .filter(|(_, entry)| inherited.contains(entry))
            .map(|(position, _)| parent.declaring_package(field_name, &Value::from(position)))
            .collect();
    packages.extend(std::iter::repeat(own_package.map(str::to_string)).take(own_count));
    for (position, package) in packages.iter().enumerate() {
        variant.set_declaring_package(field_name, Value::from(position), package.as_deref());
    }
    Ok(())
}

/// A field value of an entry a design holds: the value of the key of a mapping, a null for any other entry.
fn get_field(item: &Value, key_field: &str) -> Value {
    item.get_field(key_field)
}

/// `list(value or [])`.
fn listed(value: &Value) -> Result<Vec<Value>> {
    if value.truthy() {
        Ok(fields::iterate(value)?)
    } else {
        Ok(Vec::new())
    }
}

/// An override item of a list of records that is no mapping, with the list it was given for.
struct RawItem {
    field: &'static str,
    item: Value,
}

/// The override items that are no mapping, the first one of each list of records.
#[derive(Default)]
struct RawItems(Vec<RawItem>);

impl RawItems {
    fn first(&self, field: &str) -> Option<&Value> {
        self.0.iter().find(|raw| raw.field == field).map(|raw| &raw.item)
    }

    /// The fault of the first reader of an item that is no record: it has no attribute of one.
    fn fault(kind: ErrorKind, item: &Value, attribute: &str) -> Result<()> {
        Err(Error::new(kind, PyError::attribute(item, attribute).message))
    }
}

/// Merge `override_list` into `base_list`.
///
/// If `key_field` is provided, items with matching `key_field` in `override_list` replace those in `base_list`.
/// Otherwise, items are appended.
fn merge_list(base_list: &Value, override_list: &Value, key_field: Option<&str>) -> Result<Value> {
    if !override_list.truthy() {
        return Ok(if base_list.truthy() {
            base_list.clone()
        } else {
            Value::List(Vec::new())
        });
    }

    let mut merged_list = listed(base_list)?;

    if let Some(key_field) = key_field.filter(|key_field| !key_field.is_empty()) {
        // Create a map for quick lookup and replacement
        let mut base_map: IndexMap<Value, usize> = IndexMap::new();
        for (index, item) in merged_list.iter().enumerate() {
            let key = get_field(item, key_field);
            if !key.is_null() {
                base_map.insert(hashable(&key)?.clone(), index);
            }
        }

        for item in fields::iterate(override_list)? {
            let key = get_field(&item, key_field);
            match base_map.get(&key).filter(|_| key.truthy()) {
                Some(index) => merged_list[*index] = item,
                None => {
                    if key.truthy() {
                        hashable(&key)?;
                    }
                    merged_list.push(item);
                }
            }
        }
    } else {
        // Simple append if no key_field is provided
        merged_list.extend(fields::iterate(override_list)?);
    }

    Ok(Value::List(merged_list))
}

/// Merge the override items of a list of records, each read by `converter`, into the records of the base.
///
/// A record whose key is the key of a record of the base replaces it; any other one is appended. An item that
/// is no mapping is no record: the first one is noted in `raw`.
fn merge_records<T: FieldAccess + Clone>(
    field: &'static str,
    base_list: Option<&[T]>,
    override_list: &Value,
    key_field: &str,
    converter: fn(&Value) -> Result<T>,
    raw: &mut RawItems,
) -> Result<Vec<T>> {
    let mut merged_list: Vec<T> = base_list.map(<[T]>::to_vec).unwrap_or_default();
    if !override_list.truthy() {
        return Ok(merged_list);
    }
    let mut converted: Vec<T> = Vec::new();
    for item in fields::iterate(override_list)? {
        if item.is_map() {
            converted.push(converter(&item)?);
        } else if raw.first(field).is_none() {
            raw.0.push(RawItem { field, item });
        }
    }

    let mut base_map: IndexMap<Value, usize> = IndexMap::new();
    for (index, item) in merged_list.iter().enumerate() {
        let key = item.get_field(key_field);
        if !key.is_null() {
            base_map.insert(hashable(&key)?.clone(), index);
        }
    }
    for item in converted {
        let key = item.get_field(key_field);
        match base_map.get(&key).filter(|_| key.truthy()) {
            Some(index) => merged_list[*index] = item,
            None => merged_list.push(item),
        }
    }
    Ok(merged_list)
}

/// A removal spec that is no mapping: a value, or the set of the items of a list.
enum ScalarSpec {
    Value(Value),
    Set(Vec<Value>),
}

/// `frozenset(items)`: the items, which fail as the keys of a mapping do when they are lists or mappings.
fn frozen_set(items: &[Value]) -> Result<Vec<Value>> {
    items.iter().map(|item| hashable(item).cloned()).collect()
}

impl ScalarSpec {
    fn of(spec: &Value) -> Result<ScalarSpec> {
        match spec {
            Value::List(items) => Ok(ScalarSpec::Set(frozen_set(items)?)),
            other => Ok(ScalarSpec::Value(other.clone())),
        }
    }

    fn matches(&self, item: &ScalarSpec) -> bool {
        match (self, item) {
            (ScalarSpec::Value(left), ScalarSpec::Value(right)) => left == right,
            (ScalarSpec::Set(left), ScalarSpec::Set(right)) => {
                left.iter().all(|value| right.contains(value)) && right.iter().all(|value| left.contains(value))
            }
            _ => false,
        }
    }
}

/// What the removal specs of a list name: the keys of the mappings among them and the other ones as values.
struct Removal {
    specs: Vec<Value>,
    remove_keys: Vec<Value>,
    scalar_remove_values: Vec<ScalarSpec>,
}

impl Removal {
    fn new(remove_specs: &Value, key_field: Option<&str>) -> Result<Removal> {
        let specs = fields::iterate(remove_specs)?;

        // Prepare lookup for key-based removal
        let mut remove_keys = Vec::new();
        if let Some(key_field) = key_field {
            for spec in &specs {
                if let Some(key) = spec.as_map().and_then(|spec| spec.get(key_field)) {
                    remove_keys.push(hashable(key)?.clone());
                }
            }
        }

        // Prepare lookup for scalar removals
        let scalar_remove_values = specs
            .iter()
            .filter(|spec| !spec.is_map())
            .map(ScalarSpec::of)
            .collect::<Result<Vec<_>>>()?;
        Ok(Removal {
            specs,
            remove_keys,
            scalar_remove_values,
        })
    }

    fn names_key(&self, item_key: &Value) -> Result<bool> {
        Ok(self.remove_keys.contains(hashable(item_key)?))
    }

    fn names_scalar(&self, item: &Value) -> Result<bool> {
        let item = ScalarSpec::of(item)?;
        Ok(self.scalar_remove_values.iter().any(|spec| spec.matches(&item)))
    }
}

/// Remove items from `target_list` based on `remove_specs`.
///
/// If `key_field` is provided, remove items where `item[key_field]` matches `spec[key_field]`.
/// Otherwise, remove items that match all properties in spec.
fn remove_list(target_list: &Value, remove_specs: &Value, key_field: Option<&str>) -> Result<Value> {
    if !remove_specs.truthy() || !target_list.truthy() {
        return Ok(target_list.clone());
    }

    let key_field = key_field.filter(|key_field| !key_field.is_empty());
    let removal = Removal::new(remove_specs, key_field)?;
    let mut result_list = Vec::new();

    for item in fields::iterate(target_list)? {
        let mut should_remove = false;
        if let Some(key_field) = key_field {
            let item_key = get_field(&item, key_field);
            if removal.names_key(&item_key)? {
                should_remove = true;
            } else if item_key.is_null() && !item.is_map() {
                // Scalar item with no key_field value (e.g. bare string in a mixed list)
                should_remove = removal.names_scalar(&item)?;
            }
        } else if let Value::Map(item) = &item {
            // Subset match: checks if any dict spec matches the item
            should_remove = removal.specs.iter().filter_map(Value::as_map).any(|spec| {
                spec.iter()
                    .all(|(key, value)| item.get_key(key).unwrap_or(NULL) == value)
            });
        } else {
            should_remove = removal.names_scalar(&item)?;
        }

        if !should_remove {
            result_list.push(item);
        }
    }

    Ok(Value::List(result_list))
}

/// Remove the records of `target_list` whose key a removal spec names; a record without a key stays.
fn remove_records<T: FieldAccess>(
    target_list: &mut Option<Vec<T>>,
    remove_specs: &Value,
    key_field: &str,
) -> Result<()> {
    let Some(records) = target_list.as_mut().filter(|records| !records.is_empty()) else {
        return Ok(());
    };
    if !remove_specs.truthy() {
        return Ok(());
    }
    let removal = Removal::new(remove_specs, Some(key_field))?;
    let mut kept = Vec::with_capacity(records.len());
    for record in records.drain(..) {
        if !removal.names_key(&record.get_field(key_field))? {
            kept.push(record);
        }
    }
    *records = kept;
    Ok(())
}

/// The override section of the design of a variant: an empty mapping for a design without one.
fn override_section(config_yaml: &Value) -> Result<Value> {
    Ok(fields::get(config_yaml, "override")?
        .cloned()
        .unwrap_or_else(|| Value::Map(Map::new())))
}

/// The remove section of the design of a variant: an empty mapping for a design without one.
fn remove_section(config_yaml: &Value) -> Result<Value> {
    Ok(fields::get(config_yaml, "remove")?
        .cloned()
        .unwrap_or_else(|| Value::Map(Map::new())))
}

/// The override items a design gives for a list: `override_config.get(key, [])`.
fn override_items(override_config: &Value, key: &str) -> Result<Value> {
    Ok(fields::get(override_config, key)?
        .cloned()
        .unwrap_or_else(|| Value::List(Vec::new())))
}

/// Merge the override items of a list a design holds as free-form data.
fn merge_field(field: &mut Value, override_config: &Value, key: &str, key_field: Option<&str>) -> Result<()> {
    *field = merge_list(field, &override_items(override_config, key)?, key_field)?;
    Ok(())
}

/// Merge the override items of a list of records.
fn merge_record_field<T: FieldAccess + Clone>(
    field: &mut Option<Vec<T>>,
    override_config: &Value,
    key: &'static str,
    key_field: &str,
    converter: fn(&Value) -> Result<T>,
    raw: &mut RawItems,
) -> Result<()> {
    let merged = merge_records(
        key,
        field.as_deref(),
        &override_items(override_config, key)?,
        key_field,
        converter,
        raw,
    )?;
    *field = Some(merged);
    Ok(())
}

/// Apply the removal specs a design gives for a list it holds as free-form data.
fn remove_field(field: &mut Value, remove_config: &Value, key: &str, key_field: Option<&str>) -> Result<()> {
    if fields::contains(remove_config, key)? {
        *field = remove_list(field, fields::item(remove_config, key)?, key_field)?;
    }
    Ok(())
}

/// Apply the removal specs a design gives for a list of records.
fn remove_record_field<T: FieldAccess>(
    field: &mut Option<Vec<T>>,
    remove_config: &Value,
    key: &str,
    key_field: &str,
) -> Result<()> {
    if fields::contains(remove_config, key)? {
        remove_records(field, fields::item(remove_config, key)?, key_field)?;
    }
    Ok(())
}

/// The same for a list of records a configuration always holds.
fn with_records<T>(field: &mut Vec<T>, work: impl FnOnce(&mut Option<Vec<T>>) -> Result<()>) -> Result<()> {
    let mut records = Some(std::mem::take(field));
    let done = work(&mut records);
    *field = records.unwrap_or_default();
    done
}

/// Resolver for System entity variants.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemVariantResolver;

impl SystemVariantResolver {
    /// Apply variant rules from `config_yaml` to `system_config`, which is modified in place.
    pub fn resolve(&self, system_config: &mut SystemConfig, config_yaml: &Value) -> Result<()> {
        // Apply removals if 'remove' section exists
        let remove_config = remove_section(config_yaml)?;
        if remove_config.truthy() {
            self.apply_removals(system_config, &remove_config)?;
        }

        let override_config = override_section(config_yaml)?;
        let mut raw = RawItems::default();
        let system = system_config;
        let overrides = &override_config;
        merge_field(&mut system.arguments, overrides, "arguments", Some("name"))?;
        merge_field(&mut system.variables, overrides, "variables", Some("name"))?;
        merge_field(&mut system.variable_files, overrides, "variable_files", None)?;
        merge_field(&mut system.modes, overrides, "modes", Some("name"))?;
        // Parameter sets are appended
        merge_field(&mut system.parameter_sets, overrides, "parameter_sets", None)?;
        merge_record_field(
            &mut system.communication_domains,
            overrides,
            "communication_domains",
            "name",
            CommunicationDomain::from_dict,
            &mut raw,
        )?;
        merge_record_field(
            &mut system.compute_units,
            overrides,
            "compute_units",
            "name",
            ComputeUnit::from_dict,
            &mut raw,
        )?;
        merge_record_field(
            &mut system.domain_bridges,
            overrides,
            "domain_bridges",
            "name",
            DomainBridge::from_dict,
            &mut raw,
        )?;
        merge_field(&mut system.peripherals, overrides, "peripherals", Some("name"))?;
        merge_record_field(
            &mut system.components,
            overrides,
            "components",
            "name",
            Component::from_dict,
            &mut raw,
        )?;
        merge_field(&mut system.connections, overrides, "connections", None)?;
        merge_field(&mut system.node_groups, overrides, "node_groups", Some("name"))?;
        merge_record_field(
            &mut system.remaps,
            overrides,
            "remaps",
            "source",
            RemapEntry::from_dict,
            &mut raw,
        )?;
        SystemVariantResolver::merge_global_parameters(system, fields::get_or_null(overrides, "global_parameters")?)?;
        if fields::contains(overrides, "debug_level")? {
            system.debug_level = debug_level_value(fields::item(overrides, "debug_level")?);
        }

        // Handle mode_configs manual merge from override.modes_config section
        if system.modes.truthy() {
            if system.mode_configs.is_null() {
                system.mode_configs = Value::Map(Map::new());
            }

            // mode names are already merged in system_config.modes
            let mode_names: Vec<Value> = fields::iterate(&system.modes)?
                .iter()
                .filter_map(|mode| mode.as_map().and_then(|mode| mode.get("name")).cloned())
                .collect();

            for mode_name in mode_names {
                let mode_override = match overrides {
                    Value::Map(overrides) => overrides.get_key(hashable(&mode_name)?),
                    other => fields::get(other, &mode_name.py_str())?,
                };
                if let Some(mode_override) = mode_override {
                    match &mut system.mode_configs {
                        Value::Map(mode_configs) => {
                            mode_configs.insert(mode_name, mode_override.clone());
                        }
                        other => {
                            return Err(Error::unexpected_class(
                                "TypeError",
                                format!("'{}' object does not support item assignment", other.py_type_name()),
                            ));
                        }
                    }
                }
            }
        }

        SystemVariantResolver::check_raw_items(system, &raw)
    }

    /// Fail for an override item that is no record, as the first reader of the resolved system fails for it:
    /// the compute unit records read the domains and the units, the instance tree reads the components, then
    /// the domain bridges and the remaps are applied.
    fn check_raw_items(system: &SystemConfig, raw: &RawItems) -> Result<()> {
        let units = raw.first("compute_units");
        let domains = raw.first("communication_domains");
        let declares_units = units.is_some() || system.compute_units.as_ref().is_some_and(|units| !units.is_empty());
        if let Some(domain) = domains.filter(|_| declares_units) {
            return RawItems::fault(ErrorKind::Deployment, domain, "name");
        }
        if let Some(unit) = units {
            return RawItems::fault(ErrorKind::Deployment, unit, "communication_domain");
        }
        if let Some(domain) = domains {
            return RawItems::fault(ErrorKind::Deployment, domain, "id");
        }
        if let Some(component) = raw.first("components") {
            return RawItems::fault(ErrorKind::Validation, component, "compute_unit");
        }
        if let Some(bridge) = raw.first("domain_bridges") {
            return RawItems::fault(ErrorKind::Deployment, bridge, "name");
        }
        if let Some(remap) = raw.first("remaps") {
            return RawItems::fault(ErrorKind::Deployment, remap, "source");
        }
        Ok(())
    }

    /// Merge overriding global parameters: files are appended, values replace by name.
    fn merge_global_parameters(system_config: &mut SystemConfig, overrides: &Value) -> Result<()> {
        if !overrides.truthy() {
            return Ok(());
        }
        let empty = Value::Map(Map::new());
        let base = if system_config.global_parameters.truthy() {
            &system_config.global_parameters
        } else {
            &empty
        };
        let mut files = listed(fields::get_or_null(base, "param_files")?)?;
        let added: Vec<Value> = listed(fields::get_or_null(overrides, "param_files")?)?
            .into_iter()
            .filter(|path| !files.contains(path))
            .collect();
        files.extend(added);
        let mut values: IndexMap<Value, Value> = IndexMap::new();
        for entry in listed(fields::get_or_null(base, "param_values")?)? {
            if entry.is_map() {
                values.insert(hashable(&get_field(&entry, "name"))?.clone(), entry);
            }
        }
        for entry in listed(fields::get_or_null(overrides, "param_values")?)? {
            if entry.is_map() {
                values.insert(hashable(&get_field(&entry, "name"))?.clone(), entry);
            }
        }
        let values: Vec<Value> = values.into_values().collect();
        system_config.global_parameters =
            vmap! {"param_files" => Value::List(files), "param_values" => Value::List(values)};
        Ok(())
    }

    fn apply_removals(&self, system_config: &mut SystemConfig, remove_config: &Value) -> Result<()> {
        if fields::contains(remove_config, "components")? {
            let removed_names: Vec<Value> = fields::iterate(fields::item(remove_config, "components")?)?
                .into_iter()
                .filter_map(|spec| match &spec {
                    Value::Str(name) if !name.is_empty() => Some(spec),
                    Value::Map(named) => named.get("name").filter(|name| name.truthy()).cloned(),
                    _ => None,
                })
                .collect();
            if !removed_names.is_empty() && system_config.connections.truthy() {
                system_config.connections = Value::List(filter_connections_by_removed_entities(
                    &system_config.connections,
                    &removed_names,
                )?);
            }
        }

        let system = system_config;
        let removals = remove_config;
        remove_field(&mut system.modes, removals, "modes", Some("name"))?;
        // Remove parameter sets by value
        remove_field(&mut system.parameter_sets, removals, "parameter_sets", None)?;
        remove_record_field(
            &mut system.communication_domains,
            removals,
            "communication_domains",
            "name",
        )?;
        remove_record_field(&mut system.compute_units, removals, "compute_units", "name")?;
        remove_record_field(&mut system.domain_bridges, removals, "domain_bridges", "name")?;
        remove_field(&mut system.peripherals, removals, "peripherals", Some("name"))?;
        remove_record_field(&mut system.components, removals, "components", "name")?;
        remove_field(&mut system.arguments, removals, "arguments", Some("name"))?;
        remove_field(&mut system.variables, removals, "variables", Some("name"))?;
        remove_field(&mut system.variable_files, removals, "variable_files", None)?;
        remove_field(&mut system.connections, removals, "connections", None)?;
        remove_field(&mut system.node_groups, removals, "node_groups", Some("name"))?;
        remove_record_field(&mut system.remaps, removals, "remaps", "source")?;
        SystemVariantResolver::remove_global_parameters(system, fields::get_or_null(removals, "global_parameters")?)
    }

    /// Drop global parameter files by path and values by name.
    fn remove_global_parameters(system_config: &mut SystemConfig, removal: &Value) -> Result<()> {
        if !removal.truthy() || !system_config.global_parameters.truthy() {
            return Ok(());
        }
        let files = frozen_set(&listed(fields::get_or_null(removal, "param_files")?)?)?;
        let names = listed(fields::get_or_null(removal, "param_values")?)?
            .iter()
            .map(|spec| match spec {
                Value::Map(spec) => hashable(spec.get("name").unwrap_or(NULL)).cloned(),
                other => hashable(other).cloned(),
            })
            .collect::<Result<Vec<Value>>>()?;
        let base = &system_config.global_parameters;
        let mut kept_files = Vec::new();
        for path in listed(fields::get_or_null(base, "param_files")?)? {
            if !files.contains(hashable(&path)?) {
                kept_files.push(path);
            }
        }
        let mut kept_values = Vec::new();
        for entry in listed(fields::get_or_null(base, "param_values")?)? {
            let named = match &entry {
                Value::Map(named) => names.contains(hashable(named.get("name").unwrap_or(NULL))?),
                _ => false,
            };
            if !named {
                kept_values.push(entry);
            }
        }
        system_config.global_parameters =
            vmap! {"param_files" => Value::List(kept_files), "param_values" => Value::List(kept_values)};
        Ok(())
    }
}

/// A key an entry of an E/E architecture list is matched by: the kind of the key with a name, or with the set
/// of the endpoints of a connection.
#[derive(Clone, Debug, PartialEq, Eq)]
enum EntryKey {
    Named(&'static str, String),
    Ends(&'static str, BTreeSet<String>),
}

/// Resolver for E/E architecture entity variants.
#[derive(Clone, Copy, Debug, Default)]
pub struct EeArchitectureVariantResolver;

impl EeArchitectureVariantResolver {
    const SPECS: [(&'static str, &'static str); 3] = [("networks", "name"), ("devices", "name"), ("time_sync", "name")];

    /// Bound name of a binding: its compute unit or its peripheral; none for an entry that is no mapping.
    fn binding_keys(binding: &Value) -> Vec<EntryKey> {
        let Value::Map(binding) = binding else {
            return Vec::new();
        };
        let kind = if binding.contains_key("peripheral") {
            "peripheral"
        } else {
            "compute_unit"
        };
        match binding.get(kind) {
            Some(Value::Str(value)) => vec![EntryKey::Named(kind, value.clone())],
            _ => Vec::new(),
        }
    }

    /// Keys a connection is matched by: its name, and its kind with the set of its endpoints.
    fn connection_keys(connection: &Value) -> Vec<EntryKey> {
        let Value::Map(connection) = connection else {
            return Vec::new();
        };
        let mut keys = Vec::new();
        if let Some(Value::Str(name)) = connection.get("name") {
            keys.push(EntryKey::Named("name", name.clone()));
        }
        for kind in ["link", "bus"] {
            if let Some(Value::List(ends)) = connection.get(kind) {
                if ends.iter().all(Value::is_str) {
                    let ends = ends.iter().filter_map(Value::as_str).map(str::to_string).collect();
                    keys.push(EntryKey::Ends(kind, ends));
                }
            }
        }
        keys
    }

    /// Entries of a list with the removed ones dropped and each override replacing the entry it matches by any
    /// key, or appended when it matches none.
    fn resolve_keyed(
        base: &Value,
        removals: &Value,
        overrides: &Value,
        keys_of: fn(&Value) -> Vec<EntryKey>,
    ) -> Result<Value> {
        let shares = |left: &[EntryKey], right: &[EntryKey]| left.iter().any(|key| right.contains(key));
        let removed: Vec<EntryKey> = listed(removals)?.iter().flat_map(keys_of).collect();
        let mut entries: Vec<Value> = listed(base)?
            .into_iter()
            .filter(|entry| !shares(&removed, &keys_of(entry)))
            .collect();
        for override_entry in listed(overrides)? {
            let override_keys = keys_of(&override_entry);
            match entries.iter().position(|entry| shares(&keys_of(entry), &override_keys)) {
                Some(index) => entries[index] = override_entry,
                None => entries.push(override_entry),
            }
        }
        Ok(Value::List(entries))
    }

    /// The list a section of the design of a variant gives under `key`: `(config_yaml.get(section) or {}).get(key)`.
    fn section_list(config_yaml: &Value, section: &str, key: &str) -> Result<Value> {
        let part = fields::get_or_null(config_yaml, section)?;
        if !part.truthy() {
            return Ok(Value::Null);
        }
        Ok(fields::get_or_null(part, key)?.clone())
    }

    fn resolve_bindings(architecture: &mut EeArchitectureConfig, config_yaml: &Value) -> Result<()> {
        architecture.bindings = EeArchitectureVariantResolver::resolve_keyed(
            &architecture.bindings,
            &EeArchitectureVariantResolver::section_list(config_yaml, "remove", "bindings")?,
            &EeArchitectureVariantResolver::section_list(config_yaml, "override", "bindings")?,
            EeArchitectureVariantResolver::binding_keys,
        )?;
        Ok(())
    }

    fn resolve_connections(architecture: &mut EeArchitectureConfig, config_yaml: &Value) -> Result<()> {
        architecture.connections = EeArchitectureVariantResolver::resolve_keyed(
            &architecture.connections,
            &EeArchitectureVariantResolver::section_list(config_yaml, "remove", "connections")?,
            &EeArchitectureVariantResolver::section_list(config_yaml, "override", "connections")?,
            EeArchitectureVariantResolver::connection_keys,
        )?;
        Ok(())
    }

    fn field<'a>(architecture: &'a mut EeArchitectureConfig, name: &str) -> &'a mut Value {
        match name {
            "networks" => &mut architecture.networks,
            "devices" => &mut architecture.devices,
            _ => &mut architecture.time_sync,
        }
    }

    /// Apply variant rules from `config_yaml` to `architecture`, which is modified in place.
    pub fn resolve(&self, architecture: &mut EeArchitectureConfig, config_yaml: &Value) -> Result<()> {
        let remove_config = remove_section(config_yaml)?;
        if remove_config.truthy() {
            for (name, key_field) in EeArchitectureVariantResolver::SPECS {
                let field = EeArchitectureVariantResolver::field(architecture, name);
                remove_field(field, &remove_config, name, Some(key_field))?;
            }
        }
        let override_config = override_section(config_yaml)?;
        for (name, key_field) in EeArchitectureVariantResolver::SPECS {
            let field = EeArchitectureVariantResolver::field(architecture, name);
            merge_field(field, &override_config, name, Some(key_field))?;
        }
        EeArchitectureVariantResolver::resolve_connections(architecture, config_yaml)?;
        EeArchitectureVariantResolver::resolve_bindings(architecture, config_yaml)?;
        let main_environment =
            EeArchitectureVariantResolver::section_list(config_yaml, "override", "main_environment")?;
        if main_environment.truthy() {
            architecture.main_environment = main_environment;
        }
        Ok(())
    }
}

/// `mapping.update(other)`.
fn update_mapping(mapping: &mut Value, other: &Value) -> Result<()> {
    let Value::Map(mapping) = mapping else {
        return Err(PyError::attribute(mapping, "update").into());
    };
    match other {
        Value::Map(other) => {
            mapping.extend(other.iter().map(|(key, value)| (key.clone(), value.clone())));
            Ok(())
        }
        Value::List(_) | Value::Str(_) => {
            for (index, element) in fields::iterate(other)?.iter().enumerate() {
                let pair = match element {
                    Value::List(_) | Value::Str(_) | Value::Map(_) => fields::iterate(element)?,
                    _ => {
                        return Err(Error::unexpected_class(
                            "TypeError",
                            format!("cannot convert dictionary update sequence element #{index} to a sequence"),
                        ));
                    }
                };
                let [key, value] = &pair[..] else {
                    return Err(Error::unexpected_class(
                        "ValueError",
                        format!(
                            "dictionary update sequence element #{index} has length {}; 2 is required",
                            pair.len()
                        ),
                    ));
                };
                mapping.insert(hashable(key)?.clone(), value.clone());
            }
            Ok(())
        }
        other => Err(Error::unexpected_class(
            "TypeError",
            format!("'{}' object is not iterable", other.py_type_name()),
        )),
    }
}

/// Resolver for Node entity variants.
#[derive(Clone, Copy, Debug, Default)]
pub struct NodeVariantResolver;

impl NodeVariantResolver {
    /// Apply variant rules from `config_yaml` to `node_config`, which is modified in place.
    pub fn resolve(&self, node_config: &mut NodeConfig, config_yaml: &Value) -> Result<()> {
        // Apply removals first
        let remove_config = remove_section(config_yaml)?;
        if remove_config.truthy() {
            self.apply_removals(node_config, &remove_config)?;
        }

        let override_config = override_section(config_yaml)?;
        let overrides = &override_config;

        // 1. Launch (dict merge)
        if fields::contains(overrides, "launch")? {
            if node_config.launch.is_null() {
                node_config.launch = Value::Map(Map::new());
            }
            update_mapping(&mut node_config.launch, fields::item(overrides, "launch")?)?;
        }
        if fields::contains(overrides, "debug")? {
            node_config.debug = matches!(fields::item(overrides, "debug")?, Value::Bool(true));
        }

        let mut raw = RawItems::default();
        let node = node_config;
        with_records(&mut node.inputs, |inputs| {
            merge_record_field(inputs, overrides, "inputs", "name", PortDefinition::from_dict, &mut raw)
        })?;
        with_records(&mut node.outputs, |outputs| {
            merge_record_field(
                outputs,
                overrides,
                "outputs",
                "name",
                PortDefinition::from_dict,
                &mut raw,
            )
        })?;
        merge_record_field(
            &mut node.param_files,
            overrides,
            "param_files",
            "name",
            ParameterFileDefinition::from_dict,
            &mut raw,
        )?;
        merge_record_field(
            &mut node.param_values,
            overrides,
            "param_values",
            "name",
            ParameterValueDefinition::from_dict,
            &mut raw,
        )?;
        merge_field(&mut node.processes, overrides, "processes", Some("name"))?;

        // The parameters of a node are read by name, the values before the files.
        for field in ["param_values", "param_files", "inputs", "outputs"] {
            if let Some(item) = raw.first(field) {
                return RawItems::fault(ErrorKind::Validation, item, "name");
            }
        }
        Ok(())
    }

    fn apply_removals(&self, node_config: &mut NodeConfig, remove_config: &Value) -> Result<()> {
        let node = node_config;
        with_records(&mut node.inputs, |inputs| {
            remove_record_field(inputs, remove_config, "inputs", "name")
        })?;
        with_records(&mut node.outputs, |outputs| {
            remove_record_field(outputs, remove_config, "outputs", "name")
        })?;
        remove_record_field(&mut node.param_files, remove_config, "param_files", "name")?;
        remove_record_field(&mut node.param_values, remove_config, "param_values", "name")?;
        // processes remain as dicts
        remove_field(&mut node.processes, remove_config, "processes", Some("name"))
    }
}

/// Resolver for Module entity variants.
#[derive(Clone, Copy, Debug, Default)]
pub struct ModuleVariantResolver;

impl ModuleVariantResolver {
    /// Apply variant rules from `config_yaml` to `module_config`, which is modified in place.
    pub fn resolve(&self, module_config: &mut ModuleConfig, config_yaml: &Value) -> Result<()> {
        // Apply removals first
        let remove_config = remove_section(config_yaml)?;
        if remove_config.truthy() {
            self.apply_removals(module_config, &remove_config)?;
        }

        let override_config = override_section(config_yaml)?;
        let overrides = &override_config;
        let mut raw = RawItems::default();
        let module = module_config;
        merge_field(&mut module.instances, overrides, "instances", Some("name"))?;
        with_records(&mut module.inputs, |inputs| {
            merge_record_field(inputs, overrides, "inputs", "name", PortDefinition::from_dict, &mut raw)
        })?;
        with_records(&mut module.outputs, |outputs| {
            merge_record_field(
                outputs,
                overrides,
                "outputs",
                "name",
                PortDefinition::from_dict,
                &mut raw,
            )
        })?;
        merge_field(&mut module.connections, overrides, "connections", None)?;

        for field in ["inputs", "outputs"] {
            if let Some(item) = raw.first(field) {
                return RawItems::fault(ErrorKind::Validation, item, "name");
            }
        }
        Ok(())
    }

    fn apply_removals(&self, module_config: &mut ModuleConfig, remove_config: &Value) -> Result<()> {
        if fields::contains(remove_config, "instances")? {
            let removed_names: Vec<Value> = fields::iterate(fields::item(remove_config, "instances")?)?
                .iter()
                .filter_map(|spec| spec.as_map().and_then(|spec| spec.get("name")))
                .filter(|name| name.truthy())
                .cloned()
                .collect();
            if !removed_names.is_empty() && module_config.connections.truthy() {
                module_config.connections = Value::List(filter_connections_by_removed_entities(
                    &module_config.connections,
                    &removed_names,
                )?);
            }
        }

        let module = module_config;
        remove_field(&mut module.instances, remove_config, "instances", Some("name"))?;
        with_records(&mut module.inputs, |inputs| {
            remove_record_field(inputs, remove_config, "inputs", "name")
        })?;
        with_records(&mut module.outputs, |outputs| {
            remove_record_field(outputs, remove_config, "outputs", "name")
        })?;
        remove_field(&mut module.connections, remove_config, "connections", None)
    }
}
