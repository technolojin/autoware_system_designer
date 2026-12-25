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

//! Queue events: a `to_queue` outcome fills a node-owned queue, a `reads` entry binds a reader to it.
//!
//! Filling is a trigger relation, so the filler's rate reaches the queue and stops there; reading carries no
//! rate, so the reader keeps the rate of its own trigger.

use awsd_base::{vlist, vmap, Result};
use awsd_model::model::events::{Event, Process, QueueEvent};
use awsd_model::model::namespace::Namespace;
use indexmap::IndexMap;

fn namespace() -> Namespace {
    Namespace::of(["ns"])
}

fn queues(name: &str) -> IndexMap<String, Event> {
    IndexMap::from([(name.to_string(), QueueEvent::new(name, namespace()))])
}

#[test]
fn test_queue_not_found_names_the_queues_filled() {
    let process = Process::new(
        "run",
        namespace(),
        vmap! {"reads" => vlist![vmap! {"from_queue" => "imu"}]},
    );
    let Err(error) = process.set_reads(&queues("imuu")) else {
        panic!("the queue is not filled");
    };
    assert!(error.is_value_error());
    assert_eq!(
        error.message(),
        "Queue not found: imu (no process of this node has 'to_queue: imu'; queues filled: imuu)"
    );
}

#[test]
fn test_queue_is_not_a_trigger_condition() {
    let config = vmap! {"trigger_conditions" => vlist![vmap! {"queue" => "imu"}], "outcomes" => vlist![]};
    let process = Process::new("run", namespace(), config);
    let Err(error) = process.set_condition(&[process.event.clone()], &[]) else {
        panic!("a queue is no trigger condition");
    };
    assert!(error.is_value_error());
    assert_eq!(error.message(), "Invalid event type to set trigger: queue");
}

#[test]
fn test_reads_accepts_only_from_queue() {
    let process = Process::new(
        "run",
        namespace(),
        vmap! {"reads" => vlist![vmap! {"on_queue" => "imu"}]},
    );
    let Err(error) = process.set_reads(&queues("imu")) else {
        panic!("a read names a queue by `from_queue`");
    };
    assert!(error.is_value_error());
    assert_eq!(error.message(), "Invalid read type: on_queue");
}

#[test]
fn test_queue_id_is_distinct_from_a_process_of_the_same_name() -> Result<()> {
    let config = vmap! {"trigger_conditions" => vlist![], "outcomes" => vlist![vmap! {"to_queue" => "imu"}]};
    let filler = Process::new("imu", namespace(), config);
    let mut queues = IndexMap::new();
    filler.set_outcomes(&[filler.event.clone()], &[], &mut queues)?;
    assert_ne!(queues["imu"].unique_id(), filler.event.unique_id());
    assert_eq!(filler.event.actions(), [queues["imu"].clone()]);
    Ok(())
}
