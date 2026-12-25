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

//! Events and processes of an instance: the processes a node design declares and the rates of the event graph.

use awsd_base::{format_source, Error, Logger, Map, Result, SourceLocation, Value};
use awsd_model::model::events::{
    resolve_event_rates, unknown_trigger_condition, Event, EventError, Process, MAX_VISITS,
};
use awsd_model::model::fields;
use indexmap::IndexMap;

use super::link_manager::source_from_config;
use crate::builder::instances::instances::Instance;

static LOGGER: Logger = Logger::new("autoware_system_designer.builder.graph.event_manager");

/// Processes of a design-only node that declares none: its outputs fire once, its inputs end their chains.
fn design_only_processes(on_input_events: &[Event], to_output_events: &[Event]) -> Vec<Value> {
    let mut processes = Vec::new();
    let outputs: Vec<String> = to_output_events
        .iter()
        .map(|event| event.name().chars().skip("output_".len()).collect())
        .collect();
    if !outputs.is_empty() {
        let mut once = Map::new();
        once.insert("once", Value::Null);
        let outcomes: Vec<Value> = outputs
            .iter()
            .map(|name| {
                let mut outcome = Map::new();
                outcome.insert("to_output", name.clone());
                Value::Map(outcome)
            })
            .collect();
        let mut process = Map::new();
        process.insert("name", "design_only_output");
        process.insert("trigger_conditions", Value::List(vec![Value::Map(once)]));
        process.insert("outcomes", Value::List(outcomes));
        processes.push(Value::Map(process));
    }
    for event in on_input_events {
        let name: String = event.name().chars().skip("input_".len()).collect();
        let mut on_input = Map::new();
        on_input.insert("on_input", name.clone());
        let mut terminal = Map::new();
        terminal.insert("terminal", Value::Null);
        let mut process = Map::new();
        process.insert("name", format!("design_only_input_{name}"));
        process.insert("trigger_conditions", Value::List(vec![Value::Map(on_input)]));
        process.insert("outcomes", Value::List(vec![Value::Map(terminal)]));
        processes.push(Value::Map(process));
    }
    processes
}

/// Apply a string resolver to every string of a config tree.
fn resolve_substitutions(value: &Value, resolve: &dyn Fn(&str) -> Result<Value>) -> Result<Value> {
    match value {
        Value::Str(text) => resolve(text),
        Value::Map(map) => {
            let mut resolved = Map::new();
            for (key, item) in map.iter() {
                resolved.insert(key.clone(), resolve_substitutions(item, resolve)?);
            }
            Ok(Value::Map(resolved))
        }
        Value::List(items) => Ok(Value::List(
            items
                .iter()
                .map(|item| resolve_substitutions(item, resolve))
                .collect::<Result<Vec<Value>>>()?,
        )),
        other => Ok(other.clone()),
    }
}

/// A fault of the design in a process is a node configuration error at the place of the process; any other
/// failure of the event model is passed on.
fn process_error(error: EventError, source: &SourceLocation) -> Box<Error> {
    if error.is_value_error() {
        Error::node_configuration(format!("{error}{}", format_source(Some(source))))
    } else {
        error.into()
    }
}

/// Processes, queues and events of one instance.
#[derive(Default)]
pub struct EventManagerState {
    pub(crate) processes: Vec<Process>,
    /// Node-owned queues, keyed by the name `to_queue` gives them.
    pub(crate) queues: IndexMap<String, Event>,
    pub(crate) event_list: Vec<Event>,
}

/// Manages event and process operations for an instance.
#[derive(Clone, Copy)]
pub struct EventManager<'a> {
    instance: &'a Instance,
}

impl<'a> EventManager<'a> {
    pub(crate) fn new(instance: &'a Instance) -> EventManager<'a> {
        EventManager { instance }
    }

    /// The processes of the instance.
    pub fn processes(&self) -> Vec<Process> {
        self.instance.with(|inner| inner.event_manager.processes.clone())
    }

    /// Node-owned queues, keyed by the name `to_queue` gives them.
    pub fn queues(&self) -> IndexMap<String, Event> {
        self.instance.with(|inner| inner.event_manager.queues.clone())
    }

    /// Build the processes of every node in the subtree.
    ///
    /// Runs after the tree's parameters are final and before any rate propagates, so `${parameter ...}` in a
    /// trigger reads the node's effective value and downstream process events exist when an upstream rate
    /// reaches them.
    pub fn initialize_processes(&self) -> Result<()> {
        self.initialize_node_processes()?;
        for child in self.instance.child_instances() {
            child.event_manager().initialize_processes()?;
        }
        Ok(())
    }

    /// Initialize processes for node entity; substitutions resolve against the node's parameters.
    pub fn initialize_node_processes(&self) -> Result<()> {
        // node-group containers are synthesized nodes without a design file
        let Some(configuration) = self.instance.configuration().filter(|_| self.instance.is_node()) else {
            return Ok(());
        };
        let Some(node_config) = configuration.as_node() else {
            return Err(Error::unexpected_class(
                "AttributeError",
                format!("'{}' object has no attribute 'processes'", configuration.class_name()),
            ));
        };

        // connect port events and the process events
        let on_input_events = self.instance.link_manager().get_input_events();
        let to_output_events = self.instance.link_manager().get_output_events();

        // parse processes and get trigger conditions and output conditions
        let mut sources = Vec::new();
        let mut process_configs = if node_config.processes.truthy() {
            fields::iterate(&node_config.processes)?
        } else {
            Vec::new()
        };
        let generated = process_configs.is_empty() && self.instance.design_only();
        if generated {
            process_configs = design_only_processes(&on_input_events, &to_output_events);
        }
        let mut processes = self.processes();
        for (idx, process_config) in process_configs.iter().enumerate() {
            let yaml_path = if generated {
                "/launch/launch_state".to_string()
            } else {
                format!("/processes/{idx}")
            };
            let src = source_from_config(&configuration, Some(&yaml_path));
            let process_config = resolve_substitutions(process_config, &|text| {
                self.instance
                    .parameter_manager()
                    .resolve_substitutions(&Value::from(text), Some(&src))
            })?;
            let name = fields::get_or_null(&process_config, "name")?.clone();
            processes.push(Process::new(name, self.instance.resolved_path(), process_config));
            sources.push(src);
        }
        self.instance
            .with_mut(|inner| inner.event_manager.processes = processes.clone());

        // set the process events
        let process_event_list: Vec<Event> = processes.iter().map(|process| process.event.clone()).collect();
        if process_event_list.is_empty() {
            // process configuration is not found
            if !self.instance.design_only() {
                let src = source_from_config(&configuration, Some("/processes"));
                LOGGER.warning(format!(
                    "No process found in {}{}",
                    self.instance.name(),
                    format_source(Some(&src))
                ));
            }
            return Ok(());
        }
        let mut queues = self.queues();
        let stored = |queues: &IndexMap<String, Event>| {
            self.instance
                .with_mut(|inner| inner.event_manager.queues = queues.clone());
        };
        for (process, src) in processes.iter().zip(&sources) {
            let unknown = unknown_trigger_condition(fields::get_or_null(&process.config_yaml, "trigger_conditions")?);
            if let Some(unknown) = unknown {
                LOGGER.warning(format!(
                    "Unknown trigger condition '{unknown}' of process '{}' in {}: the process gets no rate{}",
                    process.name.py_str(),
                    self.instance.name(),
                    format_source(Some(src))
                ));
            }
            let outcome = process
                .set_condition(&process_event_list, &on_input_events)
                .and_then(|()| process.set_outcomes(&process_event_list, &to_output_events, &mut queues));
            stored(&queues);
            outcome.map_err(|error| process_error(error, src))?;
        }
        // reads resolve after every outcome, so a queue may be filled by a later process
        for (process, src) in processes.iter().zip(&sources) {
            process.set_reads(&queues).map_err(|error| process_error(error, src))?;
        }
        for (name, queue) in &queues {
            if queue.readers().is_empty() {
                let src = source_from_config(&configuration, Some("/processes"));
                LOGGER.warning(format!(
                    "Queue '{name}' of {} is filled but read by no process (no 'reads: - from_queue: {name}'){}",
                    self.instance.name(),
                    format_source(Some(&src))
                ));
            }
        }

        // set the process events
        let mut event_list = Vec::new();
        for process in &processes {
            event_list.extend(process.get_event_list());
        }
        event_list.extend(queues.values().cloned());
        self.instance
            .with_mut(|inner| inner.event_manager.event_list = event_list);
        Ok(())
    }

    /// Settle the rates of the subtree; the graph is solved as a whole, since a rate crosses node boundaries
    /// along the links.
    pub fn set_event_tree(&self) {
        resolve_event_rates(&self.collect_event_graph(), MAX_VISITS);
    }

    /// Every event of the subtree, closed over the trigger and action edges the links add.
    pub fn collect_event_graph(&self) -> Vec<Event> {
        let mut collected: IndexMap<String, Event> = IndexMap::new();
        let mut stack = self.collect_subtree_events();
        while let Some(event) = stack.pop() {
            let unique_id = event.unique_id();
            if collected.contains_key(&unique_id) {
                continue;
            }
            stack.extend(event.triggers());
            stack.extend(event.actions());
            collected.insert(unique_id, event);
        }
        collected.into_values().collect()
    }

    /// The events the subtree declares; in case of module, event_list is empty; in case of node, children is
    /// empty.
    pub fn collect_subtree_events(&self) -> Vec<Event> {
        let mut events = self.get_all_events();
        for child in self.instance.child_instances() {
            events.extend(child.event_manager().collect_subtree_events());
        }
        events
    }

    /// Get all events.
    pub fn get_all_events(&self) -> Vec<Event> {
        self.instance.with(|inner| inner.event_manager.event_list.clone())
    }
}
