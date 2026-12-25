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

//! Rates of a trigger condition: an `and` runs at its slowest condition, an `or` at its quickest, and a `once`
//! condition gates the chain without pacing it.

use awsd_base::{vlist, vmap, Result, Value};
use awsd_model::model::events::{resolve_event_rates, unknown_trigger_condition, Event, Process, MAX_VISITS};
use awsd_model::model::namespace::Namespace;
use indexmap::IndexMap;

fn namespace() -> Namespace {
    Namespace::of(["ns"])
}

/// Input events standing for the ports a condition names, each arriving at its own rate.
fn inputs(rates: &[(&str, f64)]) -> Result<IndexMap<String, Event>> {
    let mut events = IndexMap::new();
    for (name, rate) in rates {
        let event = Event::new(format!("input_{name}"), namespace(), false);
        event.set_type("on_input")?;
        event.set_frequency(Some(*rate));
        events.insert(name.to_string(), event);
    }
    Ok(events)
}

fn listed(inputs: &IndexMap<String, Event>) -> Vec<Event> {
    inputs.values().cloned().collect()
}

fn rate(trigger_conditions: Value, inputs: &IndexMap<String, Event>) -> Result<Event> {
    let config = vmap! {"trigger_conditions" => trigger_conditions, "outcomes" => vlist![]};
    let process = Process::new("run", namespace(), config);
    process.set_condition(&[process.event.clone()], &listed(inputs))?;
    let mut events = listed(inputs);
    events.extend(process.get_event_list());
    resolve_event_rates(&events, MAX_VISITS);
    Ok(process.event)
}

fn on_input(name: &str) -> Value {
    vmap! {"on_input" => name}
}

fn once(name: &str) -> Value {
    vmap! {"once" => name}
}

fn periodic(rate: f64) -> Value {
    vmap! {"periodic" => rate}
}

#[test]
fn test_and_runs_at_the_slowest_condition() -> Result<()> {
    let inputs = inputs(&[("packets", 100.0)])?;
    let event = rate(
        vlist![vmap! {"and" => vlist![on_input("packets"), periodic(10.0)]}],
        &inputs,
    )?;
    assert_eq!(event.r#type().as_deref(), Some("and"));
    assert_eq!(event.frequency(), Some(10.0));
    Ok(())
}

#[test]
fn test_or_runs_at_the_quickest_condition() -> Result<()> {
    let inputs = inputs(&[("packets", 100.0)])?;
    let event = rate(
        vlist![vmap! {"or" => vlist![on_input("packets"), periodic(10.0)]}],
        &inputs,
    )?;
    assert_eq!(event.frequency(), Some(100.0));
    Ok(())
}

#[test]
fn test_a_list_of_conditions_is_an_or() -> Result<()> {
    let inputs = inputs(&[("packets", 100.0), ("status", 1.0)])?;
    let event = rate(vlist![on_input("packets"), on_input("status")], &inputs)?;
    assert_eq!(event.frequency(), Some(100.0));
    Ok(())
}

#[test]
fn test_once_gates_an_and_without_pacing_it() -> Result<()> {
    let inputs = inputs(&[("pointcloud", 10.0), ("vector_map", 0.2)])?;
    let event = rate(
        vlist![vmap! {"and" => vlist![on_input("pointcloud"), once("vector_map")]}],
        &inputs,
    )?;
    assert_eq!(event.latches(), [inputs["vector_map"].clone()]);
    assert!(event.triggers().contains(&inputs["vector_map"]));
    assert_eq!(event.frequency(), Some(10.0));
    Ok(())
}

#[test]
fn test_a_bare_once_gates_an_and_without_pacing_it() -> Result<()> {
    let inputs = inputs(&[("pointcloud", 10.0)])?;
    let bare_once = vmap! {"once" => Value::Null};
    let event = rate(
        vlist![vmap! {"and" => vlist![on_input("pointcloud"), bare_once]}],
        &inputs,
    )?;
    assert_eq!(event.frequency(), Some(10.0));
    Ok(())
}

#[test]
fn test_a_once_alone_never_repeats() -> Result<()> {
    let inputs = inputs(&[("vector_map", 0.2)])?;
    let event = rate(vlist![once("vector_map")], &inputs)?;
    assert_eq!(event.frequency(), Some(0.0));
    Ok(())
}

#[test]
fn test_nested_chains_resolve_from_the_inside_out() -> Result<()> {
    let inputs = inputs(&[("objects", 50.0), ("trajectory", 20.0)])?;
    let either = vmap! {"or" => vlist![on_input("objects"), on_input("trajectory")]};
    let event = rate(vlist![vmap! {"and" => vlist![either, periodic(30.0)]}], &inputs)?;
    assert_eq!(event.frequency(), Some(30.0));
    Ok(())
}

#[test]
fn test_the_rate_reaches_the_outputs_of_the_process() -> Result<()> {
    let inputs = inputs(&[("packets", 100.0)])?;
    let output = Event::new("output_points", namespace(), false);
    output.set_type("to_output")?;
    let process = Process::new(
        "decode",
        namespace(),
        vmap! {
            "trigger_conditions" => vlist![vmap! {"and" => vlist![on_input("packets"), periodic(10.0)]}],
            "outcomes" => vlist![vmap! {"to_output" => "points"}],
        },
    );
    process.set_condition(&[process.event.clone()], &listed(&inputs))?;
    process.set_outcomes(&[process.event.clone()], &[output.clone()], &mut IndexMap::new())?;
    let mut events = listed(&inputs);
    events.extend(process.get_event_list());
    events.push(output.clone());
    resolve_event_rates(&events, MAX_VISITS);
    assert_eq!(output.frequency(), Some(10.0));
    Ok(())
}

#[test]
fn test_an_input_that_also_paces_is_no_latch() -> Result<()> {
    for conditions in [
        vlist![on_input("imu"), on_input("pointcloud"), once("imu")],
        vlist![once("imu"), on_input("imu"), on_input("pointcloud")],
    ] {
        let inputs = inputs(&[("imu", 100.0), ("pointcloud", 10.0)])?;
        let event = rate(vlist![vmap! {"and" => conditions}], &inputs)?;
        assert_eq!(event.latches(), []);
        assert_eq!(event.frequency(), Some(10.0));
    }
    Ok(())
}

fn timed_inputs(profiles: &[(&str, f64, f64)]) -> Result<IndexMap<String, Event>> {
    let rates: Vec<(&str, f64)> = profiles.iter().map(|(name, rate, _)| (*name, *rate)).collect();
    let inputs = inputs(&rates)?;
    for (name, _, timeout) in profiles {
        inputs[*name].set_timeout(Some(*timeout));
    }
    Ok(inputs)
}

fn fast_and_slow(operator: &str, fast: (f64, f64), slow: (f64, f64)) -> Result<Event> {
    let inputs = timed_inputs(&[("fast", fast.0, fast.1), ("slow", slow.0, slow.1)])?;
    rate(
        vlist![vmap! {operator => vlist![on_input("fast"), on_input("slow")]}],
        &inputs,
    )
}

#[test]
fn test_or_takes_the_timeout_of_its_quickest_condition() -> Result<()> {
    let event = fast_and_slow("or", (100.0, 0.05), (1.0, 2.0))?;
    assert_eq!(event.frequency(), Some(100.0));
    assert_eq!(event.timeout(), Some(0.05));
    Ok(())
}

#[test]
fn test_and_takes_the_timeout_of_its_slowest_condition() -> Result<()> {
    let event = fast_and_slow("and", (100.0, 0.05), (1.0, 2.0))?;
    assert_eq!(event.frequency(), Some(1.0));
    assert_eq!(event.timeout(), Some(2.0));
    Ok(())
}

#[test]
fn test_and_pairs_the_timeout_with_the_condition_its_rate_comes_from() -> Result<()> {
    let event = fast_and_slow("and", (10.0, 0.5), (1.0, 0.2))?;
    assert_eq!(event.frequency(), Some(1.0));
    assert_eq!(event.timeout(), Some(0.2));
    Ok(())
}

#[test]
fn test_or_pairs_the_timeout_with_the_condition_its_rate_comes_from() -> Result<()> {
    let event = fast_and_slow("or", (50.0, 1.0), (5.0, 0.1))?;
    assert_eq!(event.frequency(), Some(50.0));
    assert_eq!(event.timeout(), Some(1.0));
    Ok(())
}

#[test]
fn test_an_and_of_latches_alone_never_repeats() -> Result<()> {
    let inputs = inputs(&[("vector_map", 0.2), ("calibration", 0.1)])?;
    let event = rate(
        vlist![vmap! {"and" => vlist![once("vector_map"), once("calibration")]}],
        &inputs,
    )?;
    assert_eq!(event.pacing_triggers(), []);
    assert_eq!(event.frequency(), Some(0.0));
    Ok(())
}

#[test]
fn test_a_wide_or_listed_downstream_first_settles_at_its_quickest_condition() -> Result<()> {
    // branch i is i + 1 stages long and carries the faster rate, so the `or` sees a new
    // quickest condition each time one more branch settles
    let names: Vec<String> = (0..24).map(|i| format!("in_{i}")).collect();
    let rates: Vec<(&str, f64)> = names
        .iter()
        .enumerate()
        .map(|(i, name)| (name.as_str(), 10.0 * (i + 1) as f64))
        .collect();
    let inputs = inputs(&rates)?;
    let mut processes = Vec::new();
    for i in 0..24 {
        for depth in 0..=i {
            let condition = if depth == 0 {
                vmap! {"on_input" => format!("in_{i}")}
            } else {
                vmap! {"on_trigger" => format!("b{i}_{}", depth - 1)}
            };
            let config = vmap! {"trigger_conditions" => vlist![condition]};
            processes.push(Process::new(format!("b{i}_{depth}"), namespace(), config));
        }
    }
    let merged: Vec<Value> = (0..24).map(|i| vmap! {"on_trigger" => format!("b{i}_{i}")}).collect();
    let merge = Process::new(
        "merge",
        namespace(),
        vmap! {"trigger_conditions" => Value::List(merged)},
    );
    let tail = Process::new(
        "tail",
        namespace(),
        vmap! {"trigger_conditions" => vlist![vmap! {"on_trigger" => "merge"}]},
    );
    processes.push(merge.clone());
    processes.push(tail.clone());
    let process_events: Vec<Event> = processes.iter().map(|process| process.event.clone()).collect();
    for process in &processes {
        process.set_condition(&process_events, &listed(&inputs))?;
    }
    let mut events: Vec<Event> = processes.iter().flat_map(Process::get_event_list).collect();
    events.reverse();
    events.extend(listed(&inputs));
    resolve_event_rates(&events, MAX_VISITS);
    assert_eq!(merge.event.frequency(), Some(240.0));
    assert_eq!(tail.event.frequency(), Some(240.0));
    Ok(())
}

#[test]
fn test_expected_latency_belongs_to_the_process_gate() -> Result<()> {
    let inputs = inputs(&[("pointcloud", 10.0)])?;
    let process = Process::new(
        "run",
        namespace(),
        vmap! {
            "trigger_conditions" => vlist![vmap! {"and" => vlist![on_input("pointcloud"), periodic(10.0)]}],
            "outcomes" => vlist![],
            "expected_latency_ms" => 30.0,
        },
    );
    process.set_condition(&[process.event.clone()], &listed(&inputs))?;
    assert_eq!(process.event.expected_latency_ms(), Some(30.0));
    assert!(process.event.process_event());
    // the nested periodic condition is a gate of the chain, not a run of its own
    let children = process.event.children();
    let [condition] = children.as_slice() else {
        panic!("one nested condition is expected, got {children:?}");
    };
    assert!(!condition.process_event());
    assert_eq!(condition.expected_latency_ms(), None);
    Ok(())
}

#[test]
fn test_expected_latency_must_be_a_non_negative_number() -> Result<()> {
    let inputs = inputs(&[("pointcloud", 10.0)])?;
    for value in [Value::Float(-0.1), Value::from("fast")] {
        let process = Process::new(
            "run",
            namespace(),
            vmap! {
                "trigger_conditions" => vlist![on_input("pointcloud")],
                "outcomes" => vlist![],
                "expected_latency_ms" => value,
            },
        );
        let Err(error) = process.set_condition(&[process.event.clone()], &listed(&inputs)) else {
            panic!("a fault of the expected latency is expected");
        };
        assert!(error.is_value_error());
        assert!(error.message().contains("expected_latency_ms"), "{error}");
    }
    Ok(())
}

#[test]
fn test_a_sole_unknown_condition_is_named() {
    let on_timer = || vmap! {"on_timer" => true};
    let cases = [
        (vlist![on_timer()], Some("on_timer")),
        (vmap! {"on_inptu" => "points"}, Some("on_inptu")),
        (vlist![periodic(10.0)], None),
        (vlist![vmap! {"or" => vlist![on_input("a"), on_input("b")]}], None),
        (vlist![on_input("a"), on_timer()], None),
        (vlist![vmap! {"or" => vlist![on_timer()]}], Some("on_timer")),
        (
            vmap! {"and" => vlist![vmap! {"or" => vlist![on_timer()]}]},
            Some("on_timer"),
        ),
        (vlist![vmap! {"or" => vlist![periodic(10.0)]}], None),
        (vlist![], None),
    ];
    for (trigger_conditions, unknown) in cases {
        assert_eq!(
            unknown_trigger_condition(&trigger_conditions).as_deref(),
            unknown,
            "{trigger_conditions:?}"
        );
    }
}
