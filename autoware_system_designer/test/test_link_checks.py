# Copyright 2026 TIER IV, inc.
#
# Licensed under the Apache License, Version 2.0 (the "License");
# you may not use this file except in compliance with the License.
# You may obtain a copy of the License at
#
#     http://www.apache.org/licenses/LICENSE-2.0
#
# Unless required by applicable law or agreed to in writing, software
# distributed under the License is distributed on an "AS IS" BASIS,
# WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
# See the License for the specific language governing permissions and
# limitations under the License.

"""Links between ports: a port holds its users and servers by identity."""

from autoware_system_designer.model.links import Link
from autoware_system_designer.model.ports import InPort, OutPort

MSG = "sensor_msgs/msg/PointCloud2"


def test_ports_are_kept_by_identity():
    source = OutPort("pointcloud", MSG, ["sensing", "lidar"])
    twin_a = InPort("pointcloud", MSG, ["perception", "filter"])
    twin_b = InPort("pointcloud", MSG, ["perception", "filter"])

    Link(MSG, source, twin_a)
    Link(MSG, source, twin_a)
    Link(MSG, source, twin_b)

    assert len(source.users) == 2 and source.users[0] is twin_a and source.users[1] is twin_b
    assert twin_a.servers == [source]
