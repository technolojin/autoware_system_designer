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

//! Topic propagation across module interface ports.

use awsd_base::{ErrorKind, Result};
use awsd_model::model::links::Link;
use awsd_model::model::namespace::Namespace;
use awsd_model::model::ports::{InPort, OutPort, Port};

const MSG: &str = "sensor_msgs/msg/PointCloud2";

fn in_port(name: &str, namespace: &[&str]) -> Result<Port> {
    InPort::new(name, Some(MSG), Namespace::of(namespace.iter().copied()), None, None)
}

fn out_port(name: &str, namespace: &[&str]) -> Result<Port> {
    OutPort::new(name, Some(MSG), Namespace::of(namespace.iter().copied()), None, None)
}

fn link(from_port: &Port, to_port: &Port) -> Result<Link> {
    Link::new(Some(MSG), from_port.clone(), to_port.clone(), Namespace::new())
}

#[test]
fn test_nested_input_chain_shares_topic() -> Result<()> {
    let node_in = in_port("pointcloud", &["perception", "pipeline", "inner", "filter"])?;
    let inner_in = in_port("pointcloud", &["perception", "pipeline", "inner"])?;
    let outer_in = in_port("pointcloud", &["perception", "pipeline"])?;
    let source = out_port("pointcloud", &["sensing", "lidar"])?;

    link(&inner_in, &node_in)?;
    link(&outer_in, &inner_in)?;
    link(&source, &outer_in)?;

    assert_eq!(outer_in.get_reference_list(), [node_in.clone()]);
    for port in [&source, &outer_in, &inner_in, &node_in] {
        assert_eq!(port.get_topic(), "/sensing/lidar/pointcloud");
    }
    for port in [&outer_in, &inner_in, &node_in] {
        assert_eq!(port.servers(), [source.clone()]);
    }
    let users = source.users();
    assert_eq!(users.len(), 3);
    for port in [&outer_in, &inner_in, &node_in] {
        assert!(users.contains(port));
    }
    Ok(())
}

#[test]
fn test_nested_output_chain_shares_topic() -> Result<()> {
    let node_out = out_port("objects", &["perception", "pipeline", "inner", "merger"])?;
    let inner_out = out_port("objects", &["perception", "pipeline", "inner"])?;
    let outer_out = out_port("objects", &["perception", "pipeline"])?;
    let sink = in_port("objects", &["sink"])?;

    link(&node_out, &inner_out)?;
    link(&inner_out, &outer_out)?;
    link(&outer_out, &sink)?;

    assert_eq!(outer_out.get_reference_list(), [node_out.clone()]);
    for port in [&node_out, &inner_out, &outer_out, &sink] {
        assert_eq!(port.get_topic(), "/perception/pipeline/objects");
    }
    for port in [&node_out, &inner_out, &outer_out] {
        assert_eq!(port.users(), [sink.clone()]);
    }
    assert_eq!(sink.servers(), [node_out]);
    Ok(())
}

#[test]
fn test_nested_output_keeps_node_global_topic() -> Result<()> {
    let node_out = out_port("objects", &["perception", "pipeline", "inner", "merger"])?;
    node_out.set_is_global(true);
    node_out.set_topic(&["global"], "objects");
    let inner_out = out_port("objects", &["perception", "pipeline", "inner"])?;
    let outer_out = out_port("objects", &["perception", "pipeline"])?;
    inner_out.set_references(&[node_out.clone()])?;

    link(&inner_out, &outer_out)?;

    assert!(outer_out.is_global());
    for port in [&node_out, &inner_out, &outer_out] {
        assert_eq!(port.get_topic(), "/global/objects");
    }
    Ok(())
}

#[test]
fn test_input_reference_added_late_takes_topic() -> Result<()> {
    let node_a = in_port("pointcloud", &["perception", "pipeline", "a"])?;
    let node_b = in_port("pointcloud", &["perception", "pipeline", "b"])?;
    let shared_in = in_port("pointcloud", &["perception", "pipeline"])?;
    let source = out_port("pointcloud", &["sensing", "lidar"])?;

    link(&shared_in, &node_a)?;
    link(&source, &shared_in)?;
    link(&shared_in, &node_b)?;

    for port in [&shared_in, &node_a, &node_b] {
        assert_eq!(port.get_topic(), "/sensing/lidar/pointcloud");
    }
    Ok(())
}

#[test]
fn test_module_output_names_topic_regardless_of_link_order() -> Result<()> {
    let publisher = out_port("status", &["vehicle", "interface"])?;
    let consumer = in_port("status", &["vehicle", "converter"])?;
    let module_out = out_port("status", &["vehicle"])?;

    link(&publisher, &consumer)?;
    link(&publisher, &module_out)?;

    for port in [&publisher, &consumer, &module_out] {
        assert_eq!(port.get_topic(), "/vehicle/status");
    }
    Ok(())
}

#[test]
fn test_interface_ports_hold_no_topic() -> Result<()> {
    let node_in = in_port("pointcloud", &["perception", "filter"])?;
    let module_in = in_port("pointcloud", &["perception"])?;
    let node_out = out_port("objects", &["perception", "merger"])?;
    let module_out = out_port("objects", &["perception"])?;

    link(&module_in, &node_in)?;
    link(&node_out, &module_out)?;

    assert!(module_in.own_topic().is_empty() && module_out.own_topic().is_empty());
    assert!(module_in.topic().is_empty() && node_in.topic().is_empty());
    // the module output reads the topic the node port holds: a change of the one shows in the other
    assert_eq!(module_out.topic(), node_out.topic());
    node_out.set_topic(&["renamed"], "objects");
    assert_eq!(module_out.topic(), ["renamed", "objects"]);
    Ok(())
}

#[test]
fn test_port_takes_a_role_of_its_side() -> Result<()> {
    assert_eq!(
        InPort::new("a", Some("p/msg/A"), Namespace::new(), None, None)?.role(),
        "subscriber"
    );
    assert_eq!(
        OutPort::new("a", Some("p/msg/A"), Namespace::new(), None, None)?.role(),
        "publisher"
    );
    let Err(error) = InPort::new("a", Some("p/srv/A"), Namespace::new(), None, Some("server")) else {
        panic!("a server is no in-port");
    };
    assert_eq!(error.kind, ErrorKind::Validation);
    assert_eq!(
        error.message,
        "Port 'a' of role 'server' is no InPort: ('subscriber', 'client')"
    );
    let Err(error) = OutPort::new("a", Some("p/msg/A"), Namespace::new(), None, Some("subscriber")) else {
        panic!("a subscriber is no out-port");
    };
    assert_eq!(error.kind, ErrorKind::Validation);
    assert_eq!(
        error.message,
        "Port 'a' of role 'subscriber' is no OutPort: ('publisher', 'server')"
    );
    Ok(())
}

#[test]
fn test_service_port_carries_no_event_and_the_default_remap_of_its_side() -> Result<()> {
    type Make = fn(&str, Option<&str>, Namespace, Option<&str>, Option<&str>) -> Result<Port>;
    let cases: [(Make, &str, Option<&str>, &str); 4] = [
        (InPort::new, "subscriber", Some("on_input"), "~/input/a"),
        (OutPort::new, "publisher", Some("to_output"), "~/output/a"),
        (InPort::new, "client", None, "~/input/a"),
        (OutPort::new, "server", None, "~/output/a"),
    ];
    for (make, role, event_type, remap_target) in cases {
        let port = make("a", Some("p/msg/A"), Namespace::of(["n"]), None, Some(role))?;
        assert_eq!(port.event().and_then(|event| event.r#type()).as_deref(), event_type);
        assert_eq!(port.remap_target().as_deref(), Some(remap_target));
        let remapped = make("a", Some("p/msg/A"), Namespace::of(["n"]), Some("~/b"), Some(role))?;
        assert_eq!(remapped.remap_target().as_deref(), Some("~/b"));
    }
    Ok(())
}
