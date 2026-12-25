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

//! Instances of the system hierarchy: a system, a module or a node, with its place in the tree and the state of
//! its link, parameter, launch and event managers.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::rc::{Rc, Weak};

use awsd_base::common::naming::generate_unique_id_of_text;
use awsd_base::{Error, Result, Value};
use awsd_model::common::deployment_config::deploy_config;
use awsd_model::model::config::{Config, DEFAULT_DEBUG_LEVEL};
use awsd_model::model::namespace::Namespace;
use awsd_model::model::parameters::Parameter;
use indexmap::IndexMap;

use crate::builder::config::launch_manager::LaunchManager;
use crate::builder::deployment_instance::DeploymentState;
use crate::builder::graph::event_manager::{EventManager, EventManagerState};
use crate::builder::graph::link_manager::{LinkManager, LinkManagerState};
use crate::builder::observations::ObservationRecord;
use crate::builder::parameters::parameter_manager::{ParameterManager, ParameterManagerState};
use crate::builder::parameters::parameter_resolver::ParameterResolver;
use crate::builder::parameters::parameter_set_applier::ParameterSetEntry;

/// State of one instance; held behind the shared handle `Instance`.
pub(crate) struct InstanceInner {
    /// None for a component declared without a name.
    pub(crate) name: Option<String>,
    pub(crate) namespace: Namespace,
    pub(crate) resolved_path: Namespace,
    /// Whether the resolved path ends in the missing name: such a path cannot be written.
    pub(crate) unnamed_path: bool,
    pub(crate) compute_unit: Option<String>,
    pub(crate) layer: i64,

    // configuration
    pub(crate) configuration: Option<Rc<Config>>,
    pub(crate) source_file: Option<String>,

    // launch (node instances only)
    pub(crate) launch_manager: Option<LaunchManager>,

    /// Debug instance: every node below it is a debug node.
    pub(crate) debug: bool,
    /// Entries of the parameter sets applied to a system, with whether each has a target node.
    pub(crate) parameter_set_entries: IndexMap<ParameterSetEntry, bool>,
    /// Selection a parameter set gives an observer node.
    pub(crate) observation: Option<Rc<ObservationRecord>>,
    /// Delivery parameter values the selection resolved to, by the set and entry that gave it.
    pub(crate) observation_delivery: Option<Value>,

    // instance topology
    pub(crate) entity_type: Option<String>,
    /// Name of the domain bridge this node is the process of.
    pub(crate) domain_bridge: Option<String>,
    pub(crate) parent: Option<Weak<RefCell<InstanceInner>>>,
    pub(crate) children: IndexMap<Option<String>, Instance>,
    pub(crate) parent_module_list: Vec<String>,

    // interface
    pub(crate) link_manager: LinkManagerState,

    // parameter manager
    pub(crate) parameter_manager: ParameterManagerState,

    /// Parameter resolver, set later by the deployment; the parameter manager resolves through it.
    pub(crate) parameter_resolver: Option<Rc<ParameterResolver>>,

    // event manager
    pub(crate) event_manager: EventManagerState,

    /// Global parameters of the system, set on the instance of a system declaring any.
    pub(crate) global_parameters: Option<Vec<Parameter>>,
    /// Node owning each input port of the tree, by port identity; kept on the root once it is first asked for.
    pub(crate) debug_in_port_owners: Option<Rc<HashMap<usize, Instance>>>,
    /// What a deployment instance holds on top of an instance; None for any other instance.
    pub(crate) deployment: Option<DeploymentState>,
}

/// Base of all instances in the system hierarchy.
///
/// Represents a node in the instance tree, which can be a system, module, or node. Manages configuration,
/// topology, interfaces, parameters, and events.
///
/// The handle is shared: a clone is the same instance, and two handles are equal when they are one instance.
/// The parent is held weakly; the root of a tree keeps the tree alive.
#[derive(Clone)]
pub struct Instance(Rc<RefCell<InstanceInner>>);

impl PartialEq for Instance {
    fn eq(&self, other: &Instance) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Instance {}

impl Hash for Instance {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id().hash(state);
    }
}

impl fmt::Debug for Instance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let inner = self.0.borrow();
        write!(f, "Instance({:?}, {:?})", inner.name, inner.entity_type)
    }
}

impl Instance {
    /// An instance named `name` in `namespace`; an instance deeper than the layer limit of the deployment
    /// configuration fails.
    pub fn new<S: AsRef<str>>(name: &str, compute_unit: Option<&str>, namespace: &[S], layer: i64) -> Result<Instance> {
        Instance::new_named(Some(name), compute_unit, namespace, layer)
    }

    /// An instance as `new` makes it, or one without a name: its path cannot be written until it is given a
    /// resolved path.
    pub fn new_named<S: AsRef<str>>(
        name: Option<&str>,
        compute_unit: Option<&str>,
        namespace: &[S],
        layer: i64,
    ) -> Result<Instance> {
        let namespace = Namespace::of(namespace.iter().map(|segment| segment.as_ref().to_string()));
        let resolved_path = Namespace::of(namespace.joined(&[name.unwrap_or("None")]));
        let layer_limit = deploy_config().layer_limit;
        if layer > layer_limit {
            return Err(Error::validation(format!(
                "Instance layer is too deep (limit: {layer_limit})"
            )));
        }
        Ok(Instance(Rc::new(RefCell::new(InstanceInner {
            name: name.map(str::to_string),
            namespace,
            resolved_path,
            unnamed_path: name.is_none(),
            compute_unit: compute_unit.map(str::to_string),
            layer,
            configuration: None,
            source_file: None,
            launch_manager: None,
            debug: false,
            parameter_set_entries: IndexMap::new(),
            observation: None,
            observation_delivery: None,
            entity_type: None,
            domain_bridge: None,
            parent: None,
            children: IndexMap::new(),
            parent_module_list: Vec::new(),
            link_manager: LinkManagerState::default(),
            parameter_manager: ParameterManagerState::default(),
            parameter_resolver: None,
            event_manager: EventManagerState::default(),
            global_parameters: None,
            debug_in_port_owners: None,
            deployment: None,
        }))))
    }

    /// Identity of the instance, for a table keyed by instance.
    pub fn id(&self) -> usize {
        Rc::as_ptr(&self.0) as *const () as usize
    }

    /// Read the state without copying it. `read` must not reach this instance through another handle.
    pub(crate) fn with<R>(&self, read: impl FnOnce(&InstanceInner) -> R) -> R {
        read(&self.0.borrow())
    }

    /// Change the state. `change` must not reach this instance through another handle.
    pub(crate) fn with_mut<R>(&self, change: impl FnOnce(&mut InstanceInner) -> R) -> R {
        change(&mut self.0.borrow_mut())
    }

    /// The name as a message prints it: `None` for an instance without one.
    pub fn name(&self) -> String {
        self.with(|inner| inner.name.clone().unwrap_or_else(|| "None".to_string()))
    }

    /// The name; None for a component declared without one.
    pub fn declared_name(&self) -> Option<String> {
        self.with(|inner| inner.name.clone())
    }

    /// Namespace the instance is placed in; the handle is shared with the instance.
    pub fn namespace(&self) -> Namespace {
        self.with(|inner| inner.namespace.clone())
    }

    /// Namespace and name of the instance; the handle is the one its ports, links and events hold.
    pub fn resolved_path(&self) -> Namespace {
        self.with(|inner| inner.resolved_path.clone())
    }

    pub fn compute_unit(&self) -> Option<String> {
        self.with(|inner| inner.compute_unit.clone())
    }

    pub fn layer(&self) -> i64 {
        self.with(|inner| inner.layer)
    }

    pub fn configuration(&self) -> Option<Rc<Config>> {
        self.with(|inner| inner.configuration.clone())
    }

    pub fn set_configuration(&self, configuration: Option<Rc<Config>>) {
        self.with_mut(|inner| inner.configuration = configuration);
    }

    pub fn source_file(&self) -> Option<String> {
        self.with(|inner| inner.source_file.clone())
    }

    pub fn set_source_file(&self, source_file: Option<String>) {
        self.with_mut(|inner| inner.source_file = source_file);
    }

    /// Launch configuration of a node instance; a copy of it.
    pub fn launch_manager(&self) -> Option<LaunchManager> {
        self.with(|inner| inner.launch_manager.clone())
    }

    pub fn set_launch_manager(&self, launch_manager: Option<LaunchManager>) {
        self.with_mut(|inner| inner.launch_manager = launch_manager);
    }

    /// Change the launch configuration in place; None for an instance without one.
    pub fn with_launch_manager_mut<R>(&self, change: impl FnOnce(&mut LaunchManager) -> R) -> Option<R> {
        self.with_mut(|inner| inner.launch_manager.as_mut().map(change))
    }

    pub fn debug(&self) -> bool {
        self.with(|inner| inner.debug)
    }

    pub fn set_debug(&self, debug: bool) {
        self.with_mut(|inner| inner.debug = debug);
    }

    /// Entries of the parameter sets applied to a system, with whether each has a target node.
    pub fn parameter_set_entries(&self) -> IndexMap<ParameterSetEntry, bool> {
        self.with(|inner| inner.parameter_set_entries.clone())
    }

    /// Selection a parameter set gives an observer node.
    pub fn observation(&self) -> Option<Rc<ObservationRecord>> {
        self.with(|inner| inner.observation.clone())
    }

    pub fn set_observation(&self, observation: Option<Rc<ObservationRecord>>) {
        self.with_mut(|inner| inner.observation = observation);
    }

    /// Delivery parameter values the selection resolved to, by the set and entry that gave it.
    pub fn observation_delivery(&self) -> Option<Value> {
        self.with(|inner| inner.observation_delivery.clone())
    }

    pub fn set_observation_delivery(&self, delivery: Option<Value>) {
        self.with_mut(|inner| inner.observation_delivery = delivery);
    }

    pub fn entity_type(&self) -> Option<String> {
        self.with(|inner| inner.entity_type.clone())
    }

    pub fn set_entity_type(&self, entity_type: &str) {
        self.with_mut(|inner| inner.entity_type = Some(entity_type.to_string()));
    }

    /// Whether the instance is of the entity type `entity_type`.
    pub fn is_entity_type(&self, entity_type: &str) -> bool {
        self.with(|inner| inner.entity_type.as_deref() == Some(entity_type))
    }

    /// Whether the instance is a node.
    pub fn is_node(&self) -> bool {
        self.is_entity_type("node")
    }

    /// Name of the domain bridge this node is the process of.
    pub fn domain_bridge(&self) -> Option<String> {
        self.with(|inner| inner.domain_bridge.clone())
    }

    pub fn set_domain_bridge(&self, domain_bridge: Option<String>) {
        self.with_mut(|inner| inner.domain_bridge = domain_bridge);
    }

    pub fn parent(&self) -> Option<Instance> {
        self.with(|inner| inner.parent.as_ref().and_then(Weak::upgrade).map(Instance))
    }

    pub fn set_parent(&self, parent: &Instance) {
        self.with_mut(|inner| inner.parent = Some(Rc::downgrade(&parent.0)));
    }

    /// The root of the tree the instance is in.
    pub fn root(&self) -> Instance {
        let mut root = self.clone();
        while let Some(parent) = root.parent() {
            root = parent;
        }
        root
    }

    /// The children by the name they were added under as a message prints it, in the order added.
    pub fn children(&self) -> Vec<(String, Instance)> {
        self.with(|inner| {
            inner
                .children
                .iter()
                .map(|(key, child)| (key.clone().unwrap_or_else(|| "None".to_string()), child.clone()))
                .collect()
        })
    }

    /// The names the children were added under, in the order added; None for a child without a name.
    pub fn child_keys(&self) -> Vec<Option<String>> {
        self.with(|inner| inner.children.keys().cloned().collect())
    }

    /// The children in the order added.
    pub fn child_instances(&self) -> Vec<Instance> {
        self.with(|inner| inner.children.values().cloned().collect())
    }

    pub fn child(&self, name: &str) -> Option<Instance> {
        self.child_named(Some(name))
    }

    /// The child added under `name`, or the one added without a name.
    pub fn child_named(&self, name: Option<&str>) -> Option<Instance> {
        let key = name.map(str::to_string);
        self.with(|inner| inner.children.get(&key).cloned())
    }

    pub fn has_child(&self, name: &str) -> bool {
        self.child(name).is_some()
    }

    /// Add a child under `name`; a child already of that name is replaced in its place.
    pub fn insert_child(&self, name: &str, child: Instance) {
        self.insert_child_named(Some(name), child);
    }

    /// Add a child under `name` or under no name; a child already there is replaced in its place.
    pub fn insert_child_named(&self, name: Option<&str>, child: Instance) {
        self.with_mut(|inner| inner.children.insert(name.map(str::to_string), child));
    }

    pub fn parent_module_list(&self) -> Vec<String> {
        self.with(|inner| inner.parent_module_list.clone())
    }

    pub fn set_parent_module_list(&self, modules: Vec<String>) {
        self.with_mut(|inner| inner.parent_module_list = modules);
    }

    /// Ports, connections and links of the instance.
    pub fn link_manager(&self) -> LinkManager<'_> {
        LinkManager::new(self)
    }

    /// Parameters and parameter files of the instance.
    pub fn parameter_manager(&self) -> ParameterManager<'_> {
        ParameterManager::new(self)
    }

    /// Events and processes of the instance.
    pub fn event_manager(&self) -> EventManager<'_> {
        EventManager::new(self)
    }

    pub fn parameter_resolver(&self) -> Option<Rc<ParameterResolver>> {
        self.with(|inner| inner.parameter_resolver.clone())
    }

    /// Global parameters of the system, on the instance of a system declaring any.
    pub fn global_parameters(&self) -> Option<Vec<Parameter>> {
        self.with(|inner| inner.global_parameters.clone())
    }

    pub fn set_global_parameters(&self, parameters: Vec<Parameter>) {
        self.with_mut(|inner| inner.global_parameters = Some(parameters));
    }

    /// Set resolved path and synchronize exported port namespace.
    pub fn set_resolved_path<S: AsRef<str>>(&self, resolved_path: &[S]) {
        let domain = self.resolved_path().domain();
        let resolved_path = Namespace::with_domain(
            resolved_path.iter().map(|segment| segment.as_ref().to_string()),
            &domain,
        );
        self.with_mut(|inner| {
            inner.resolved_path = resolved_path;
            inner.unnamed_path = false;
        });
    }

    /// Communication domain the instance runs in; empty without declared domains.
    pub fn communication_domain(&self) -> String {
        self.resolved_path().domain()
    }

    /// Place the instance in a communication domain. Its path carries the domain, so the ids of the ports,
    /// links and events on the path are unique per domain.
    pub fn set_communication_domain(&self, domain: &str) {
        self.resolved_path().set_domain(domain);
    }

    /// Set the parameter resolver for this instance and propagate to parameter manager.
    pub fn set_parameter_resolver(&self, parameter_resolver: Option<Rc<ParameterResolver>>) {
        self.with_mut(|inner| inner.parameter_resolver = parameter_resolver.clone());

        // Recursively set for all children
        for child in self.child_instances() {
            child.set_parameter_resolver(parameter_resolver.clone());
        }
    }

    /// Get the full path of this instance in the hierarchy; the path of an instance without a name, and not
    /// given a resolved path, is written with `None` for the name.
    pub fn path(&self) -> String {
        if self.is_entity_type("system") {
            return "/".to_string();
        }
        self.resolved_path().to_string()
    }

    /// The full path of this instance; a path ending in a missing name cannot be joined.
    pub fn try_path(&self) -> Result<String> {
        if self.is_entity_type("system") {
            return Ok("/".to_string());
        }
        let (unnamed_path, position) = self.with(|inner| (inner.unnamed_path, inner.resolved_path.segments().len()));
        if unnamed_path {
            return Err(Error::unexpected_class(
                "TypeError",
                format!(
                    "sequence item {}: expected str instance, NoneType found",
                    position.saturating_sub(1)
                ),
            ));
        }
        Ok(self.resolved_path().to_string())
    }

    /// A node in the graph for its ports only, as its node configuration declares.
    pub fn design_only(&self) -> bool {
        self.configuration()
            .is_some_and(|configuration| configuration.as_node().is_some_and(|node| node.design_only()))
    }

    /// Debug level of the system the instance is built in.
    pub fn debug_level(&self) -> String {
        match self.root().configuration() {
            Some(configuration) => match configuration.as_system() {
                Some(system) => system.effective_debug_level(),
                None => DEFAULT_DEBUG_LEVEL.to_string(),
            },
            None => DEFAULT_DEBUG_LEVEL.to_string(),
        }
    }

    /// A debug node its debug level turns off.
    pub fn debug_off(&self) -> bool {
        self.debug() && self.debug_level() == "off"
    }

    /// A node the deployment starts: neither design-only nor a debug node its debug level turns off.
    pub fn launched(&self) -> bool {
        !self.design_only() && !self.debug_off()
    }

    pub fn unique_id(&self) -> String {
        let (compute_unit, layer, name) = self.with(|inner| {
            (
                inner.compute_unit.clone().unwrap_or_default(),
                // a layer of zero names nothing, as an empty component
                if inner.layer == 0 {
                    String::new()
                } else {
                    inner.layer.to_string()
                },
                inner.name.clone().unwrap_or_default(),
            )
        });
        generate_unique_id_of_text(&self.path(), &["instance", &compute_unit, &layer, &name])
    }

    /// The unique id; an instance whose path cannot be written has none.
    pub fn try_unique_id(&self) -> Result<String> {
        self.try_path()?;
        Ok(self.unique_id())
    }

    pub fn check_ports(&self) -> Result<()> {
        for child in self.child_instances() {
            child.check_ports()?;
        }
        self.link_manager().check_ports()
    }

    /// This instance and every instance below it, parents first.
    pub fn iter_tree(&self) -> Vec<Instance> {
        let mut instances = Vec::new();
        self.collect_tree(&mut instances);
        instances
    }

    fn collect_tree(&self, instances: &mut Vec<Instance>) {
        instances.push(self.clone());
        for child in self.child_instances() {
            child.collect_tree(instances);
        }
    }

    pub fn set_event_tree(&self) -> Result<()> {
        // delegate to event manager; every node's processes exist before any rate propagates
        self.event_manager().initialize_processes()?;
        self.event_manager().set_event_tree();
        Ok(())
    }
}
