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

//! Checks a link makes of the ports it connects.

use awsd_base::Result;
use awsd_model::model::links::Link;
use awsd_model::model::namespace::Namespace;
use awsd_model::model::ports::{InPort, OutPort};

const MSG: &str = "sensor_msgs/msg/PointCloud2";

#[test]
fn test_ports_are_kept_by_identity() -> Result<()> {
    let source = OutPort::new("pointcloud", Some(MSG), Namespace::of(["sensing", "lidar"]), None, None)?;
    let twin_a = InPort::new(
        "pointcloud",
        Some(MSG),
        Namespace::of(["perception", "filter"]),
        None,
        None,
    )?;
    let twin_b = InPort::new(
        "pointcloud",
        Some(MSG),
        Namespace::of(["perception", "filter"]),
        None,
        None,
    )?;

    Link::new(Some(MSG), source.clone(), twin_a.clone(), Namespace::new())?;
    Link::new(Some(MSG), source.clone(), twin_a.clone(), Namespace::new())?;
    Link::new(Some(MSG), source.clone(), twin_b.clone(), Namespace::new())?;

    let users = source.users();
    assert!(users.len() == 2 && users[0] == twin_a && users[1] == twin_b);
    assert_ne!(twin_a, twin_b);
    assert_eq!(twin_a.unique_id(), twin_b.unique_id());
    assert_eq!(twin_a.servers(), [source]);
    Ok(())
}
