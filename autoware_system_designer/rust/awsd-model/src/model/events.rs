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

//! Events of a deployment: what activates a process, what a process activates, and the rate each event
//! settles at.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use awsd_base::common::naming::generate_unique_id;
use awsd_base::{pyfmt, vmap, Error, Logger, Value};
use indexmap::IndexMap;

use crate::model::fields::{self, PyError};
use crate::model::namespace::Namespace;
use crate::model::serde::Dump;

static LOGGER: Logger = Logger::new("autoware_system_designer.model.events");

/// Types of an event.
///
/// - `on_input`: activate the event when the input is received
/// - `on_trigger`: activate the event when the trigger is activated
/// - `once`: fulfill the condition if the input is received once
/// - `periodic`: periodically activate this event
/// - `queue`: data parked by a process for whichever process reads it next
pub const TYPE_LIST: [&str; 7] = [
    "on_input",
    "on_trigger",
    "once",
    "periodic",
    "to_trigger",
    "to_output",
    "queue",
];

/// Types of a chain of conditions.
pub const CHAIN_LIST: [&str; 2] = ["and", "or"];

pub const TRIGGER_CONDITION_KEYS: [&str; 6] = ["on_input", "on_trigger", "once", "periodic", "and", "or"];

pub const TRIGGER_CHAIN_KEYS: [&str; 2] = ["and", "or"];

/// A failure of the event model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EventError {
    /// A fault of the design: the `ValueError` the caller of the event model reports with its source.
    Value(String),
    /// Any other exception, which no caller catches: a configuration of a shape the event model does not read.
    Other(PyError),
}

impl EventError {
    fn value(message: impl Into<String>) -> EventError {
        EventError::Value(message.into())
    }

    /// The message alone, as `str(exc)` gives it.
    pub fn message(&self) -> &str {
        match self {
            EventError::Value(message) => message,
            EventError::Other(error) => &error.message,
        }
    }

    /// Name of the exception class.
    pub fn class(&self) -> &'static str {
        match self {
            EventError::Value(_) => "ValueError",
            EventError::Other(error) => error.class,
        }
    }

    /// True for the `ValueError` a caller catches.
    pub fn is_value_error(&self) -> bool {
        matches!(self, EventError::Value(_))
    }
}

impl fmt::Display for EventError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for EventError {}

impl From<PyError> for EventError {
    fn from(error: PyError) -> Self {
        EventError::Other(error)
    }
}

/// An event failure nothing catches is an unexpected failure carrying its text.
impl From<EventError> for Box<Error> {
    fn from(error: EventError) -> Self {
        Error::unexpected_class(error.class(), error.message().to_string())
    }
}

type EventResult<T> = Result<T, EventError>;

/// What an event is; `Event::class_name` gives the name of a kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EventKind {
    /// A plain event.
    Event,
    /// Node-owned buffer between a process that fills it and the processes that read it.
    QueueEvent,
    /// The trigger condition of a process, or a nested condition of one.
    EventChain,
    /// The event of a topic port.
    PortEvent,
}

#[derive(Debug)]
struct EventInner {
    kind: EventKind,
    name: Value,
    namespace: Namespace,
    r#type: Option<String>,
    process_event: bool,
    triggers: Vec<Event>,
    latches: Vec<Event>,
    actions: Vec<Event>,
    reads: Vec<Event>,
    frequency: Option<f64>,
    warn_rate: Option<f64>,
    error_rate: Option<f64>,
    timeout: Option<f64>,
    expected_latency_ms: Option<f64>,
    is_set: bool,
    /// Events reading this queue when they run; of a queue event.
    readers: Vec<Event>,
    /// Nested conditions; of an event chain.
    children: Vec<Event>,
    /// "input" or "output"; of a port event.
    direction: String,
    /// Of a port event.
    port_name: String,
}

/// An event of the deployment: a shared object, as the events it triggers and is triggered by hold it.
///
/// Cloning the handle shares the event; two handles are equal when they are one object. The events of a
/// graph refer to each other in both directions (`triggers` and `actions`, `reads` and `readers`), so a graph
/// lives as long as the process.
///
/// One type stands for every kind of event: `kind` tells which one an event is, `Event::new` makes a plain
/// event, and `QueueEvent::new`, `EventChain::new` and `PortEvent::new` make the others.
#[derive(Clone)]
pub struct Event(Rc<RefCell<EventInner>>);

impl PartialEq for Event {
    fn eq(&self, other: &Event) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Event {}

impl Hash for Event {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id().hash(state);
    }
}

impl fmt::Debug for Event {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let inner = self.0.borrow();
        write!(f, "{:?}({}, {})", inner.kind, inner.name.py_repr(), inner.namespace)
    }
}

/// Makes the events that are queues.
pub struct QueueEvent;

impl QueueEvent {
    /// A queue of a node: filling is a trigger relation, so the fill rate propagates to the queue and stops
    /// there; reading is recorded on both ends and carries no rate.
    // one type stands for the classes, so the constructor of a class makes that type
    #[allow(clippy::new_ret_no_self)]
    pub fn new(name: impl Into<Value>, namespace: Namespace) -> Event {
        let event = Event::make(EventKind::QueueEvent, name.into(), namespace, false);
        event.0.borrow_mut().r#type = Some("queue".to_string());
        if LOGGER.debug_enabled() {
            LOGGER.debug(format!("Event '{}' set type 'queue'", event.unique_id()));
        }
        event
    }
}

/// Makes the events that are chains of conditions.
pub struct EventChain;

impl EventChain {
    /// The condition of a process (`is_process_event`), or a nested condition of one.
    // one type stands for the classes, so the constructor of a class makes that type
    #[allow(clippy::new_ret_no_self)]
    pub fn new(name: impl Into<Value>, namespace: Namespace, is_process_event: bool) -> Event {
        Event::make(EventKind::EventChain, name.into(), namespace, is_process_event)
    }
}

/// Makes the events of ports.
pub struct PortEvent;

impl PortEvent {
    /// The event of the port `port_name` on the `direction` side ("input" or "output") of an instance.
    // one type stands for the classes, so the constructor of a class makes that type
    #[allow(clippy::new_ret_no_self)]
    pub fn new(name: impl Into<Value>, namespace: Namespace, direction: &str, port_name: &str) -> Event {
        let event = Event::make(EventKind::PortEvent, name.into(), namespace, false);
        {
            let mut inner = event.0.borrow_mut();
            inner.direction = direction.to_string();
            inner.port_name = port_name.to_string();
        }
        event
    }
}

/// `left + right` of a name and a text: the joined text when the name is a string.
fn name_concat(name: &Value, text: &str) -> Result<String, PyError> {
    match name {
        Value::Str(name) => Ok(format!("{name}{text}")),
        Value::List(_) => Err(PyError::new(
            "TypeError",
            "can only concatenate list (not \"str\") to list",
        )),
        other => Err(PyError::new(
            "TypeError",
            format!(
                "unsupported operand type(s) for +: '{}' and 'str'",
                other.py_type_name()
            ),
        )),
    }
}

/// Unique id of a namespace and components: a component that is not true is left out, any other is its text.
fn unique_id_of(namespace: &Namespace, components: &[&Value]) -> String {
    let texts: Vec<String> = components.iter().filter(|c| c.truthy()).map(|c| c.py_str()).collect();
    let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
    namespace.with(|segments, domain| generate_unique_id(segments, domain, &texts))
}

fn is_listed(list: &[&str], key: &Value) -> bool {
    matches!(key, Value::Str(key) if list.contains(&key.as_str()))
}

fn is_text(value: &Value, text: &str) -> bool {
    value.as_str() == Some(text)
}

fn uid_list(events: &[Event]) -> String {
    let ids: Vec<String> = events.iter().map(Event::unique_id).collect();
    pyfmt::str_list_repr(&ids)
}

impl Event {
    fn make(kind: EventKind, name: Value, namespace: Namespace, is_process_event: bool) -> Event {
        Event(Rc::new(RefCell::new(EventInner {
            kind,
            name,
            namespace,
            r#type: None,
            process_event: is_process_event,
            triggers: Vec::new(),
            latches: Vec::new(),
            actions: Vec::new(),
            reads: Vec::new(),
            frequency: None,
            warn_rate: None,
            error_rate: None,
            timeout: None,
            expected_latency_ms: None,
            is_set: false,
            readers: Vec::new(),
            children: Vec::new(),
            direction: String::new(),
            port_name: String::new(),
        })))
    }

    /// A plain event; the namespace is held, not copied.
    pub fn new(name: impl Into<Value>, namespace: Namespace, is_process_event: bool) -> Event {
        Event::make(EventKind::Event, name.into(), namespace, is_process_event)
    }

    /// Identity of the object, for a table keyed by event.
    pub fn id(&self) -> usize {
        Rc::as_ptr(&self.0) as *const () as usize
    }

    pub fn kind(&self) -> EventKind {
        self.0.borrow().kind
    }

    pub fn is_queue(&self) -> bool {
        self.kind() == EventKind::QueueEvent
    }

    pub fn is_chain(&self) -> bool {
        self.kind() == EventKind::EventChain
    }

    pub fn is_port_event(&self) -> bool {
        self.kind() == EventKind::PortEvent
    }

    /// Name of the class of the event.
    pub fn class_name(&self) -> &'static str {
        match self.kind() {
            EventKind::Event => "Event",
            EventKind::QueueEvent => "QueueEvent",
            EventKind::EventChain => "EventChain",
            EventKind::PortEvent => "PortEvent",
        }
    }

    /// Name of the event as a message prints it.
    pub fn name(&self) -> String {
        self.0.borrow().name.py_str()
    }

    /// Name of the event as it was given: a string, unless the design names a process by another value.
    pub fn name_value(&self) -> Value {
        self.0.borrow().name.clone()
    }

    /// Path of the instance the event belongs to: the shared object, not a copy.
    pub fn namespace(&self) -> Namespace {
        self.0.borrow().namespace.clone()
    }

    /// Type of the event: one of `TYPE_LIST`, or of `CHAIN_LIST` for a chain; None until it is set.
    pub fn r#type(&self) -> Option<String> {
        self.0.borrow().r#type.clone()
    }

    fn type_is(&self, type_str: &str) -> bool {
        self.0.borrow().r#type.as_deref() == Some(type_str)
    }

    pub fn process_event(&self) -> bool {
        self.0.borrow().process_event
    }

    /// Children triggers.
    pub fn triggers(&self) -> Vec<Event> {
        self.0.borrow().triggers.clone()
    }

    /// Triggers that only gate this event: satisfied for good once they arrive, so they set no rate.
    pub fn latches(&self) -> Vec<Event> {
        self.0.borrow().latches.clone()
    }

    /// Events to trigger when this event is activated.
    pub fn actions(&self) -> Vec<Event> {
        self.0.borrow().actions.clone()
    }

    /// Queues this event reads when it runs; a read neither fires it nor paces it.
    pub fn reads(&self) -> Vec<Event> {
        self.0.borrow().reads.clone()
    }

    /// Events reading this queue when they run; none for an event that is no queue.
    pub fn readers(&self) -> Vec<Event> {
        self.0.borrow().readers.clone()
    }

    /// Nested conditions of a chain; none for an event that is no chain.
    pub fn children(&self) -> Vec<Event> {
        self.0.borrow().children.clone()
    }

    /// Side of the port of a port event: "input" or "output".
    pub fn direction(&self) -> String {
        self.0.borrow().direction.clone()
    }

    /// Name of the port of a port event.
    pub fn port_name(&self) -> String {
        self.0.borrow().port_name.clone()
    }

    pub fn frequency(&self) -> Option<f64> {
        self.0.borrow().frequency
    }

    pub fn set_frequency(&self, frequency: Option<f64>) {
        self.0.borrow_mut().frequency = frequency;
    }

    pub fn warn_rate(&self) -> Option<f64> {
        self.0.borrow().warn_rate
    }

    pub fn set_warn_rate(&self, warn_rate: Option<f64>) {
        self.0.borrow_mut().warn_rate = warn_rate;
    }

    pub fn error_rate(&self) -> Option<f64> {
        self.0.borrow().error_rate
    }

    pub fn set_error_rate(&self, error_rate: Option<f64>) {
        self.0.borrow_mut().error_rate = error_rate;
    }

    /// Seconds without an activation before the event counts as timed out.
    pub fn timeout(&self) -> Option<f64> {
        self.0.borrow().timeout
    }

    pub fn set_timeout(&self, timeout: Option<f64>) {
        self.0.borrow_mut().timeout = timeout;
    }

    /// Run the design expects of a process, in milliseconds; a condition gate runs nothing.
    pub fn expected_latency_ms(&self) -> Option<f64> {
        self.0.borrow().expected_latency_ms
    }

    pub fn set_expected_latency_ms(&self, expected_latency_ms: Option<f64>) {
        self.0.borrow_mut().expected_latency_ms = expected_latency_ms;
    }

    pub fn is_set(&self) -> bool {
        self.0.borrow().is_set
    }

    pub fn set_is_set(&self, is_set: bool) {
        self.0.borrow_mut().is_set = is_set;
    }

    pub fn unique_id(&self) -> String {
        let inner = self.0.borrow();
        match inner.kind {
            EventKind::Event | EventKind::EventChain => {
                unique_id_of(&inner.namespace, &[&Value::from("event"), &inner.name])
            }
            EventKind::QueueEvent => unique_id_of(&inner.namespace, &[&Value::from("queue"), &inner.name]),
            // Match the unique id format of the port.
            EventKind::PortEvent => inner.namespace.unique_id(&["port", &inner.direction, &inner.port_name]),
        }
    }

    /// A condition that carries its own rate: `periodic` repeats at it, `once` never repeats.
    pub fn is_clock(&self) -> bool {
        matches!(self.0.borrow().r#type.as_deref(), Some("periodic" | "once"))
    }

    /// The triggers that set the rate of this event; a latch only gates it.
    pub fn pacing_triggers(&self) -> Vec<Event> {
        let latch_ids: HashSet<String> = self.latches().iter().map(Event::unique_id).collect();
        self.triggers()
            .into_iter()
            .filter(|trigger| !latch_ids.contains(&trigger.unique_id()))
            .collect()
    }

    /// Rate fields hold Hz or seconds as floats; substitutions are resolved before the config arrives.
    pub fn as_rate(key: &str, value: &Value) -> EventResult<f64> {
        let number = match value {
            Value::Int(number) => Some(*number as f64),
            Value::Float(number) => Some(*number),
            Value::Str(text) => pyfmt::parse_float(text),
            _ => None,
        };
        number.ok_or_else(|| EventError::value(format!("'{key}' must be a number, got {}", value.py_repr())))
    }

    pub fn set_type(&self, type_str: &str) -> EventResult<()> {
        let is_chain = self.is_chain();
        if !(TYPE_LIST.contains(&type_str) || (is_chain && CHAIN_LIST.contains(&type_str))) {
            let what = if is_chain { "event chain type" } else { "event type" };
            return Err(EventError::value(format!("Invalid {what}: {type_str}")));
        }
        self.0.borrow_mut().r#type = Some(type_str.to_string());
        if LOGGER.debug_enabled() {
            let class = if is_chain { "EventChain" } else { "Event" };
            LOGGER.debug(format!("{class} '{}' set type '{type_str}'", self.unique_id()));
        }
        Ok(())
    }

    /// `set_type` for a type that is any value: one that is no string is no type.
    fn set_type_value(&self, type_value: &Value) -> EventResult<()> {
        match type_value {
            Value::Str(type_str) => self.set_type(type_str),
            other => {
                let what = if self.is_chain() {
                    "event chain type"
                } else {
                    "event type"
                };
                Err(EventError::value(format!("Invalid {what}: {}", other.py_str())))
            }
        }
    }

    fn holds(events: &[Event], unique_id: &str) -> bool {
        events.iter().any(|event| event.unique_id() == unique_id)
    }

    /// Add an event this one is triggered by; with `vise_versa`, this event becomes an action of it.
    pub fn add_trigger_event(&self, event: &Event, vise_versa: bool) -> EventResult<()> {
        let own_id = self.unique_id();
        let event_id = event.unique_id();
        if event_id == own_id {
            return Err(EventError::value(format!("Event cannot trigger itself: {own_id}")));
        }
        if Event::holds(&self.triggers(), &event_id) {
            return Ok(());
        }
        self.0.borrow_mut().triggers.push(event.clone());
        LOGGER.debug(format!("Event '{own_id}' added trigger '{event_id}'"));
        if vise_versa {
            event.add_action_event(self, false)?;
        }
        Ok(())
    }

    /// Add an event this one triggers; with `vise_versa`, this event becomes a trigger of it.
    pub fn add_action_event(&self, event: &Event, vise_versa: bool) -> EventResult<()> {
        let own_id = self.unique_id();
        let event_id = event.unique_id();
        if event_id == own_id {
            return Err(EventError::value(format!("Event cannot trigger itself: {own_id}")));
        }
        if Event::holds(&self.actions(), &event_id) {
            return Ok(());
        }
        self.0.borrow_mut().actions.push(event.clone());
        LOGGER.debug(format!("Event '{own_id}' added action '{event_id}'"));
        if vise_versa {
            event.add_trigger_event(self, false)?;
        }
        Ok(())
    }

    /// A trigger that sets the rate; it outranks a latch on the same event.
    pub fn add_pacing_event(&self, event: &Event) -> EventResult<()> {
        self.add_trigger_event(event, true)?;
        let event_id = event.unique_id();
        let latches: Vec<Event> = self
            .latches()
            .into_iter()
            .filter(|latch| latch.unique_id() != event_id)
            .collect();
        self.0.borrow_mut().latches = latches;
        Ok(())
    }

    pub fn add_latch_event(&self, event: &Event) -> EventResult<()> {
        // a trigger already wired here either paces the event or is this latch
        let event_id = event.unique_id();
        if Event::holds(&self.triggers(), &event_id) {
            return Ok(());
        }
        self.add_trigger_event(event, true)?;
        self.0.borrow_mut().latches.push(event.clone());
        if LOGGER.debug_enabled() {
            LOGGER.debug(format!("Event '{}' added latch '{event_id}'", self.unique_id()));
        }
        Ok(())
    }

    /// Read a queue when this event runs; the queue records this event as a reader.
    pub fn add_read_event(&self, queue: &Event) -> EventResult<()> {
        let queue_id = queue.unique_id();
        if Event::holds(&self.reads(), &queue_id) {
            return Ok(());
        }
        self.0.borrow_mut().reads.push(queue.clone());
        queue.add_reader_event(self)?;
        if LOGGER.debug_enabled() {
            LOGGER.debug(format!("Event '{}' added read '{queue_id}'", self.unique_id()));
        }
        Ok(())
    }

    /// Record an event reading this queue; only a queue has readers.
    pub fn add_reader_event(&self, event: &Event) -> EventResult<()> {
        if !self.is_queue() {
            return Err(EventError::Other(PyError::new(
                "AttributeError",
                format!("'{}' object has no attribute 'add_reader_event'", self.class_name()),
            )));
        }
        if Event::holds(&self.readers(), &event.unique_id()) {
            return Ok(());
        }
        self.0.borrow_mut().readers.push(event.clone());
        Ok(())
    }

    /// Key and value of the first condition of a trigger configuration.
    pub fn determine_type(config_yaml: &Value) -> EventResult<(Value, Value)> {
        if fields::length(config_yaml)? == 0 {
            return Err(EventError::value("Config is empty"));
        }
        let first_config = fields::iterate(config_yaml)?.into_iter().next().unwrap_or(Value::Null);
        match &first_config {
            Value::Str(type_key) => {
                let value = fields::get_or_null(config_yaml, type_key)?.clone();
                Ok((first_config, value))
            }
            Value::Map(first) => match first.iter().next() {
                Some((type_key, value)) => Ok((type_key.clone(), value.clone())),
                None => Err(EventError::Other(PyError::new("IndexError", "list index out of range"))),
            },
            _ => Err(EventError::value("Invalid config format for event type determination")),
        }
    }

    /// Wire this event to the event a trigger condition names, and take the rates the condition declares.
    ///
    /// `process_list` holds the process events an `on_trigger` condition names, `on_input_list` the input
    /// events an `on_input` or `once` condition names.
    pub fn set_trigger(&self, config_yaml: &Value, process_list: &[Event], on_input_list: &[Event]) -> EventResult<()> {
        // get the config type
        let (config_key, config_value) = Event::determine_type(config_yaml)?;

        // a list holding one condition stands for the condition
        let config_yaml = match config_yaml {
            Value::List(items) if items.len() == 1 => &items[0],
            other => other,
        };

        if !is_listed(&TYPE_LIST, &config_key) {
            return Err(EventError::value(format!(
                "Invalid event type: {}",
                config_key.py_str()
            )));
        }
        // incoming event
        if is_text(&config_key, "periodic") {
            let frequency = Event::as_rate("periodic", &config_value)?;
            let mut inner = self.0.borrow_mut();
            inner.frequency = Some(frequency);
            inner.is_set = true;
        } else if is_text(&config_key, "once") && config_value.is_null() {
            // a bare `once` folded into a chain only gates it; alone it is the condition itself
            if self.type_is("once") {
                let mut inner = self.0.borrow_mut();
                inner.frequency = Some(0.0);
                inner.warn_rate = Some(0.0);
                inner.error_rate = Some(0.0);
                inner.timeout = Some(0.0);
                inner.is_set = true;
            }
        } else if is_text(&config_key, "on_input") || is_text(&config_key, "once") {
            // search the event in the on_input_list
            let mut found = None;
            for event in on_input_list {
                if event.name_value() == Value::Str(fields::concat("input_", &config_value)?) {
                    found = Some(event);
                    break;
                }
            }
            let Some(event) = found else {
                return Err(EventError::value(format!(
                    "Input event not found: {}",
                    config_value.py_str()
                )));
            };
            if is_text(&config_key, "once") && !self.type_is("once") {
                self.add_latch_event(event)?;
            } else {
                self.add_pacing_event(event)?;
            }
        } else if is_text(&config_key, "on_trigger") {
            // search the event in the process_list
            let Some(event) = process_list.iter().find(|event| event.name_value() == config_value) else {
                return Err(EventError::value(format!(
                    "Trigger event not found: {}",
                    config_value.py_str()
                )));
            };
            self.add_trigger_event(event, true)?;
        } else {
            return Err(EventError::value(format!(
                "Invalid event type to set trigger: {}",
                config_key.py_str()
            )));
        }

        // set the topic monitor configurations, if available
        let Value::Map(config) = config_yaml else {
            return Err(PyError::attribute(config_yaml, "keys").into());
        };
        if let Some(warn_rate) = config.get("warn_rate") {
            self.0.borrow_mut().warn_rate = Some(Event::as_rate("warn_rate", warn_rate)?);
        }
        if let Some(error_rate) = config.get("error_rate") {
            self.0.borrow_mut().error_rate = Some(Event::as_rate("error_rate", error_rate)?);
        }
        if let Some(timeout) = config.get("timeout") {
            self.0.borrow_mut().timeout = Some(Event::as_rate("timeout", timeout)?);
        }

        if LOGGER.debug_enabled() {
            LOGGER.debug(format!(
                "Event '{}' configured as '{}' ({}); triggers={}",
                self.unique_id(),
                fields::text_or_none(&self.r#type()),
                config_key.py_str(),
                uid_list(&self.triggers())
            ));
        }
        Ok(())
    }

    /// Read the trigger conditions of a process into this chain: a condition names an event, a rate, or a
    /// nested `and` / `or` of conditions; a list of conditions is an `or`.
    ///
    /// `child_idx` numbers the nested conditions made here. Only a chain reads conditions.
    pub fn set_chain(
        &self,
        config_yaml: &Value,
        process_list: &[Event],
        on_input_list: &[Event],
        child_idx: usize,
    ) -> EventResult<()> {
        if !self.is_chain() {
            return Err(EventError::Other(PyError::new(
                "AttributeError",
                format!("'{}' object has no attribute 'set_chain'", self.class_name()),
            )));
        }
        let mut child_idx = child_idx;
        if LOGGER.debug_enabled() {
            LOGGER.debug(format!(
                "EventChain '{}' parsing chain config: {}",
                self.unique_id(),
                config_yaml.py_str()
            ));
        }
        match config_yaml {
            Value::Map(_) => {
                let (config_key, config_value) = Event::determine_type(config_yaml)?;
                if is_listed(&TYPE_LIST, &config_key) {
                    self.set_type_value(&config_key)?;
                    self.set_trigger(config_yaml, process_list, on_input_list)?;
                } else if is_listed(&CHAIN_LIST, &config_key) {
                    if fields::length(&config_value)? == 1 {
                        let only = first_item(&config_value)?;
                        self.set_chain(&only, process_list, on_input_list, 0)?;
                    } else {
                        self.set_type_value(&config_key)?;
                        for chain in fields::iterate(&config_value)? {
                            let (chain_key, _) = Event::determine_type(&chain)?;
                            if is_text(&chain_key, "periodic") || is_listed(&CHAIN_LIST, &chain_key) {
                                // a nested condition fires the process; it is no run of its own
                                let name = name_concat(&self.name_value(), &format!("_{child_idx}"))?;
                                let event = EventChain::new(name, self.namespace(), false);
                                child_idx += 1;
                                event.set_chain(&chain, process_list, on_input_list, 0)?;
                                self.add_trigger_event(&event, true)?;
                                self.0.borrow_mut().children.push(event);
                            } else if is_listed(&TYPE_LIST, &chain_key) {
                                self.set_trigger(&chain, process_list, on_input_list)?;
                            } else {
                                return Err(EventError::value(format!(
                                    "Invalid trigger condition type: {}",
                                    chain_key.py_str()
                                )));
                            }
                        }
                    }
                }
            }
            Value::List(items) => {
                if let [only] = items.as_slice() {
                    self.set_chain(only, process_list, on_input_list, 0)?;
                } else {
                    let config_dict = vmap! {"or" => config_yaml.clone()};
                    self.set_chain(&config_dict, process_list, on_input_list, 0)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// The nested conditions below this chain, the deepest first.
    pub fn get_children(&self) -> Vec<Event> {
        let children = self.children();
        let mut children_list = Vec::new();
        for child in &children {
            children_list.extend(child.get_children());
        }
        children_list.extend(children);
        children_list
    }
}

/// `value[0]` of the value of an `and` or `or` holding one condition.
fn first_item(value: &Value) -> Result<Value, PyError> {
    match value {
        Value::List(items) => items
            .first()
            .cloned()
            .ok_or_else(|| PyError::new("IndexError", "list index out of range")),
        Value::Str(text) => Ok(Value::Str(text.chars().take(1).collect())),
        Value::Map(map) => map
            .get_key(&Value::Int(0))
            .cloned()
            .ok_or_else(|| PyError::new("KeyError", "0")),
        other => Err(PyError::new(
            "TypeError",
            format!("'{}' object is not subscriptable", other.py_type_name()),
        )),
    }
}

fn ids_of(events: &[Event]) -> Value {
    Value::List(events.iter().map(|event| Value::Str(event.unique_id())).collect())
}

impl Dump for Event {
    fn dump(&self) -> Value {
        let inner = self.0.borrow();
        let mut data = awsd_base::Map::new();
        data.insert("name", inner.name.clone());
        data.insert("type", inner.r#type.clone());
        data.insert("process_event", inner.process_event);
        data.insert("trigger_ids", ids_of(&inner.triggers));
        data.insert("latch_ids", ids_of(&inner.latches));
        data.insert("action_ids", ids_of(&inner.actions));
        data.insert("read_ids", ids_of(&inner.reads));
        let rates = [
            ("frequency_hz", inner.frequency),
            ("warn_rate_hz", inner.warn_rate),
            ("error_rate_hz", inner.error_rate),
            ("timeout_s", inner.timeout),
            ("expected_latency_ms", inner.expected_latency_ms),
        ];
        for (key, rate) in rates {
            if let Some(rate) = rate {
                data.insert(key, rate);
            }
        }
        if inner.kind == EventKind::QueueEvent {
            data.insert("reader_ids", ids_of(&inner.readers));
        }
        drop(inner);
        data.insert("unique_id", self.unique_id());
        Value::Map(data)
    }
}

/// Key of a sole trigger condition the event model does not know; such a process runs at no rate.
///
/// The sole condition of a list or of an and/or chain stands for the list or the chain.
pub fn unknown_trigger_condition(trigger_conditions: &Value) -> Option<String> {
    let mut condition = trigger_conditions;
    loop {
        if let Value::List(items) = condition {
            if let [only] = items.as_slice() {
                condition = only;
                continue;
            }
        }
        let (key, value) = condition.as_map()?.iter().next()?;
        if is_listed(&TRIGGER_CHAIN_KEYS, key) {
            if let Value::List(items) = value {
                if let [only] = items.as_slice() {
                    condition = only;
                    continue;
                }
            }
        }
        return if is_listed(&TRIGGER_CONDITION_KEYS, key) {
            None
        } else {
            Some(key.py_str())
        };
    }
}

/// A process of a node: what triggers it and what it produces.
#[derive(Clone, Debug)]
pub struct Process {
    /// Name of the process: a string, unless the design names it by another value.
    pub name: Value,
    /// Path of the node: the shared object, held by the events of the process too.
    pub namespace: Namespace,
    /// The process as its design declares it.
    pub config_yaml: Value,
    /// The trigger condition of the process.
    pub event: Event,
}

impl Process {
    pub fn new(name: impl Into<Value>, namespace: Namespace, config_yaml: Value) -> Process {
        let name = name.into();
        let event = EventChain::new(name.clone(), namespace.clone(), true);
        Process {
            name,
            namespace,
            config_yaml,
            event,
        }
    }

    pub fn unique_id(&self) -> String {
        unique_id_of(&self.namespace, &[&Value::from("process"), &self.name])
    }

    fn as_latency(value: &Value) -> EventResult<f64> {
        let latency = Event::as_rate("expected_latency_ms", value)?;
        if latency < 0.0 {
            return Err(EventError::value(format!(
                "'expected_latency_ms' must not be negative, got {}",
                value.py_repr()
            )));
        }
        Ok(latency)
    }

    /// Read the trigger conditions of the process into its event.
    pub fn set_condition(&self, process_list: &[Event], on_input_list: &[Event]) -> EventResult<()> {
        let trigger_condition_config = fields::get_or_null(&self.config_yaml, "trigger_conditions")?;
        if LOGGER.debug_enabled() {
            LOGGER.debug(format!(
                "Process '{}' setting trigger condition: {}",
                self.unique_id(),
                trigger_condition_config.py_str()
            ));
        }
        self.event
            .set_chain(trigger_condition_config, process_list, on_input_list, 0)?;
        if fields::contains(&self.config_yaml, "expected_latency_ms")? {
            let latency = Process::as_latency(fields::get_or_null(&self.config_yaml, "expected_latency_ms")?)?;
            self.event.set_expected_latency_ms(Some(latency));
        }
        Ok(())
    }

    /// Wire the process to what it produces; a `to_queue` outcome declares the queue on first use.
    pub fn set_outcomes(
        &self,
        process_list: &[Event],
        to_output_events: &[Event],
        queues: &mut IndexMap<String, Event>,
    ) -> EventResult<()> {
        let outcome_config = fields::get_or_null(&self.config_yaml, "outcomes")?;
        for outcome in fields::iterate(outcome_config)? {
            let Value::Map(outcome) = &outcome else {
                return Err(PyError::attribute(&outcome, "keys").into());
            };
            let Some((outcome_type, outcome_value)) = outcome.iter().next() else {
                return Err(PyError::new("IndexError", "list index out of range").into());
            };
            if is_text(outcome_type, "to_output") {
                let mut target = None;
                for event in to_output_events {
                    if event.name_value() == Value::Str(fields::concat("output_", outcome_value)?) {
                        target = Some(event);
                        break;
                    }
                }
                let Some(target) = target else {
                    return Err(EventError::value(format!(
                        "Output event not found: {}",
                        outcome_value.py_str()
                    )));
                };
                self.event.add_action_event(target, true)?;
            } else if is_text(outcome_type, "to_trigger") {
                let Some(target) = process_list.iter().find(|event| event.name_value() == *outcome_value) else {
                    return Err(EventError::value(format!(
                        "Trigger event not found: {}",
                        outcome_value.py_str()
                    )));
                };
                self.event.add_action_event(target, true)?;
            } else if is_text(outcome_type, "to_queue") {
                let name = match outcome_value {
                    Value::Str(name) if !name.is_empty() => name,
                    other => {
                        return Err(EventError::value(format!(
                            "'to_queue' must name a queue, got {}",
                            other.py_repr()
                        )));
                    }
                };
                let queue = match queues.get(name) {
                    Some(queue) => queue.clone(),
                    None => {
                        let queue = QueueEvent::new(name.as_str(), self.namespace.clone());
                        queues.insert(name.clone(), queue.clone());
                        queue
                    }
                };
                self.event.add_action_event(&queue, true)?;
            } else if is_text(outcome_type, "terminal") {
                // end of event chain
                break;
            } else {
                return Err(EventError::value(format!(
                    "Invalid outcome type: {}",
                    outcome_type.py_str()
                )));
            }
        }
        if LOGGER.debug_enabled() {
            LOGGER.debug(format!(
                "Process '{}' outcomes configured: actions={}",
                self.unique_id(),
                uid_list(&self.event.actions())
            ));
        }
        Ok(())
    }

    /// Bind the queues the process reads; every queue must be filled by a `to_queue` of this node.
    pub fn set_reads(&self, queues: &IndexMap<String, Event>) -> EventResult<()> {
        let reads = fields::get_or_null(&self.config_yaml, "reads")?;
        if !reads.truthy() {
            return Ok(());
        }
        for read in fields::iterate(reads)? {
            let entry = match &read {
                Value::Map(entry) if entry.len() == 1 => entry.iter().next(),
                _ => None,
            };
            let Some((read_type, read_value)) = entry else {
                return Err(EventError::value(format!("Invalid read entry: {}", read.py_repr())));
            };
            if !is_text(read_type, "from_queue") {
                return Err(EventError::value(format!("Invalid read type: {}", read_type.py_str())));
            }
            let queue = match read_value {
                Value::Str(name) => queues.get(name),
                Value::List(_) | Value::Map(_) => {
                    return Err(
                        PyError::new("TypeError", format!("unhashable type: '{}'", read_value.py_type_name())).into(),
                    );
                }
                _ => None,
            };
            let Some(queue) = queue else {
                let mut known: Vec<&str> = queues.keys().map(String::as_str).collect();
                known.sort_unstable();
                let known = if known.is_empty() {
                    "none".to_string()
                } else {
                    known.join(", ")
                };
                let read_value = read_value.py_str();
                return Err(EventError::value(format!(
                    "Queue not found: {read_value} (no process of this node has 'to_queue: {read_value}'; \
                     queues filled: {known})"
                )));
            };
            self.event.add_read_event(queue)?;
        }
        Ok(())
    }

    /// The events of the process: its nested conditions, then its condition.
    pub fn get_event_list(&self) -> Vec<Event> {
        let mut events = self.event.get_children();
        events.push(self.event.clone());
        events
    }
}

/// Frequency, warn rate, error rate and timeout of an event.
type RateProfile = [Option<f64>; 4];

fn profile(event: &Event) -> RateProfile {
    let inner = event.0.borrow();
    [inner.frequency, inner.warn_rate, inner.error_rate, inner.timeout]
}

/// `max(values)`: the first of the greatest values, a value that is no number never being greater.
fn first_max(values: &[f64]) -> Option<f64> {
    let mut values = values.iter().copied();
    let mut best = values.next()?;
    for value in values {
        if value > best {
            best = value;
        }
    }
    Some(best)
}

/// `min(values)`: the first of the least values.
fn first_min(values: &[f64]) -> Option<f64> {
    let mut values = values.iter().copied();
    let mut best = values.next()?;
    for value in values {
        if value < best {
            best = value;
        }
    }
    Some(best)
}

/// The value an event takes from its pacing triggers; a `0.0` rate is a one-shot and paces nothing.
fn inherit(values: &[Option<f64>], slowest: bool) -> Option<f64> {
    let known: Vec<f64> = values.iter().flatten().copied().collect();
    if known.is_empty() {
        return None;
    }
    if !slowest {
        return first_max(&known);
    }
    let paced: Vec<f64> = known.into_iter().filter(|value| *value != 0.0).collect();
    Some(first_min(&paced).unwrap_or(0.0))
}

/// The wait of the conditions the rate comes from: the longest when the event fires at the slowest, else the
/// shortest; a `0.0` timeout is a one-shot.
fn inherit_timeout(triggers: &[Event], slowest: bool, frequency: Option<f64>) -> Option<f64> {
    let mut known: Vec<f64> = triggers
        .iter()
        .filter(|trigger| frequency.is_some() && trigger.frequency() == frequency)
        .filter_map(Event::timeout)
        .collect();
    if known.is_empty() {
        known = triggers.iter().filter_map(Event::timeout).collect();
    }
    if known.is_empty() {
        return None;
    }
    if slowest {
        return first_max(&known);
    }
    let waits: Vec<f64> = known.into_iter().filter(|value| *value != 0.0).collect();
    Some(first_min(&waits).unwrap_or(0.0))
}

/// Whether two rates are the same: equal numbers, or both absent. Two rates that are no number count as the
/// same one, as an event handed on the rate it held before.
fn same_rate(left: Option<f64>, right: Option<f64>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => left == right || (left.is_nan() && right.is_nan()),
        _ => false,
    }
}

/// Recompute the rate profile of one event; true when it moved.
fn settle(event: &Event, declared: &RateProfile) -> bool {
    let before = profile(event);
    let triggers = event.pacing_triggers();
    // an event gated by latches alone is satisfied for good once they arrive, so like a clock it
    // keeps what it declares and never repeats
    let settled: RateProfile = if event.is_clock() || (triggers.is_empty() && !event.latches().is_empty()) {
        [Some(declared[0].unwrap_or(0.0)), declared[1], declared[2], declared[3]]
    } else {
        // an `and` fires no faster than its slowest condition, every other event as fast as its
        // quickest; `timeout` is the wait of the condition the rate comes from
        let slowest = event.type_is("and");
        let of = |rate: fn(&Event) -> Option<f64>| -> Vec<Option<f64>> { triggers.iter().map(rate).collect() };
        let frequency = inherit(&of(Event::frequency), slowest);
        let inherited = [
            frequency,
            inherit(&of(Event::warn_rate), slowest),
            inherit(&of(Event::error_rate), slowest),
            inherit_timeout(&triggers, slowest, frequency),
        ];
        [
            declared[0].or(inherited[0]),
            declared[1].or(inherited[1]),
            declared[2].or(inherited[2]),
            declared[3].or(inherited[3]),
        ]
    };
    {
        let mut inner = event.0.borrow_mut();
        inner.frequency = settled[0];
        inner.warn_rate = settled[1];
        inner.error_rate = settled[2];
        inner.timeout = settled[3];
    }
    !settled
        .iter()
        .zip(before.iter())
        .all(|(after, before)| same_rate(*after, *before))
}

/// Strongly connected components of the pacing edges, upstream first; a latch edge carries no rate, so it
/// neither orders nor closes a loop.
fn pacing_components(events: &IndexMap<String, Event>) -> Vec<Vec<String>> {
    let succ: IndexMap<&str, Vec<String>> = events
        .iter()
        .map(|(uid, event)| {
            let successors = event
                .actions()
                .iter()
                .filter(|action| action.latches().iter().all(|latch| latch.unique_id() != *uid))
                .map(Event::unique_id)
                .filter(|action_id| events.contains_key(action_id))
                .collect();
            (uid.as_str(), successors)
        })
        .collect();
    let no_successors: Vec<String> = Vec::new();
    let successors_of = |node: &str| succ.get(node).unwrap_or(&no_successors);

    let mut index: HashMap<&str, usize> = HashMap::new();
    let mut low: HashMap<&str, usize> = HashMap::new();
    let mut stack: Vec<&str> = Vec::new();
    let mut on_stack: HashSet<&str> = HashSet::new();
    let mut components: Vec<Vec<String>> = Vec::new();
    for root in events.keys() {
        let root = root.as_str();
        if index.contains_key(root) {
            continue;
        }
        let next_index = index.len();
        index.insert(root, next_index);
        low.insert(root, next_index);
        stack.push(root);
        on_stack.insert(root);
        // Each node on the path with the place in its successors the walk has reached.
        let mut work: Vec<(&str, usize)> = vec![(root, 0)];
        while let Some((node, position)) = work.last_mut() {
            let node: &str = node;
            if let Some(next) = successors_of(node).get(*position) {
                *position += 1;
                let next = next.as_str();
                match index.get(next).copied() {
                    None => {
                        let next_index = index.len();
                        index.insert(next, next_index);
                        low.insert(next, next_index);
                        stack.push(next);
                        on_stack.insert(next);
                        work.push((next, 0));
                    }
                    Some(next_index) if on_stack.contains(next) => {
                        let node_low = low.get(node).copied().unwrap_or(next_index);
                        low.insert(node, node_low.min(next_index));
                    }
                    Some(_) => {}
                }
                continue;
            }
            work.pop();
            let node_low = low.get(node).copied().unwrap_or(0);
            if let Some((parent, _)) = work.last() {
                let parent_low = low.get(parent).copied().unwrap_or(node_low);
                low.insert(parent, parent_low.min(node_low));
            }
            if index.get(node).copied() == Some(node_low) {
                let mut component = Vec::new();
                while let Some(member) = stack.pop() {
                    on_stack.remove(member);
                    component.push(member.to_string());
                    if member == node {
                        break;
                    }
                }
                components.push(component);
            }
        }
    }
    // Tarjan closes downstream components first
    components.reverse();
    components
}

/// Visits an event on a loop gets before its rate is given up as not settling.
pub const MAX_VISITS: usize = 8;

fn rate_text(rate: Option<f64>) -> String {
    rate.map_or_else(|| "None".to_string(), pyfmt::float_repr)
}

/// Settle the rate of every event from the clocks that reach it.
///
/// A clock keeps the rate it declares; every other event takes the rate of the conditions that pace it, along
/// the trigger edges. Events settle upstream first, so an event off any loop settles once; events on a loop
/// settle by revisiting, bounded per event by `max_visits` (`MAX_VISITS` unless a caller has a reason).
pub fn resolve_event_rates(events: &[Event], max_visits: usize) {
    let mut by_id: IndexMap<String, Event> = IndexMap::new();
    for event in events {
        by_id.entry(event.unique_id()).or_insert_with(|| event.clone());
    }
    let declared: HashMap<&str, RateProfile> = by_id
        .iter()
        .map(|(uid, event)| (uid.as_str(), profile(event)))
        .collect();
    for component in pacing_components(&by_id) {
        let members: HashSet<&str> = component.iter().map(String::as_str).collect();
        let mut queue: VecDeque<String> = component.iter().cloned().collect();
        let mut queued: HashSet<String> = component.iter().cloned().collect();
        let mut visits: HashMap<String, usize> = HashMap::new();
        while let Some(uid) = queue.pop_front() {
            queued.remove(&uid);
            let (Some(event), Some(declared)) = (by_id.get(&uid), declared.get(uid.as_str())) else {
                continue;
            };
            if !settle(event, declared) {
                continue;
            }
            LOGGER.debug(format!(
                "Event '{uid}' rate settled: freq={}",
                rate_text(event.frequency())
            ));
            if members.len() == 1 {
                continue;
            }
            let visited = visits.entry(uid.clone()).or_insert(0);
            *visited += 1;
            if *visited > max_visits {
                LOGGER.warning(format!(
                    "Event '{uid}' rate does not settle: the loop it sits on mixes rates"
                ));
                continue;
            }
            for action in event.actions() {
                let action_id = action.unique_id();
                if members.contains(action_id.as_str()) && !queued.contains(&action_id) {
                    queue.push_back(action_id.clone());
                    queued.insert(action_id);
                }
            }
        }
    }
}
