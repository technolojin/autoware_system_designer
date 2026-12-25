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

"""Selectors of the topic selections parameter sets give observer nodes."""

import pytest

from autoware_system_designer.common.selectors import (
    SelectorError,
    TopicRecord,
    evaluate,
    glob_match,
    parse_selector,
)

TABLE = [
    TopicRecord(
        topic="/perception/tracks",
        message_type="std_msgs/msg/String",
        node="/perception/tracker",
        port="tracks",
        entity="Tracker",
        package="perception_pkg",
        domain="main",
        compute_unit="main_ecu",
        subscribers=("/planner",),
        within=frozenset({"perception", "perception.tracker"}),
        outputs_of=frozenset({"perception", "perception.tracker"}),
    ),
    TopicRecord(
        topic="/perception/objects",
        message_type="std_msgs/msg/String",
        node="/perception/detector",
        port="objects",
        entity="Detector",
        domain="main",
        compute_unit="main_ecu",
        subscribers=("/perception/tracker",),
        within=frozenset({"perception", "perception.detector"}),
        outputs_of=frozenset({"perception.detector"}),
        inputs_of=frozenset({"perception.tracker"}),
    ),
    TopicRecord(
        topic="/perception/detector/image/cuda",
        message_type="sensor_msgs/msg/Image",
        node="/perception/detector",
        port="image",
        entity="Detector",
        domain="main",
    ),
    TopicRecord(
        topic="/lidar/points",
        message_type="sensor_msgs/msg/PointCloud2",
        node="/lidar",
        port="points",
        entity="Lidar",
        domain="sub",
        compute_unit="sub_ecu",
        subscribers=("/perception/detector",),
        within=frozenset({"lidar"}),
        outputs_of=frozenset({"lidar"}),
        inputs_of=frozenset({"perception", "perception.detector"}),
        names=(("main", "/sub/lidar/points"),),
    ),
]


def _topics(raw, domain="main"):
    return [record.name_in(domain) for record in evaluate(parse_selector(raw), TABLE, domain).records]


@pytest.mark.parametrize(
    "pattern, text, expected",
    [
        ("/perception/*", "/perception/tracks", True),
        ("/perception/*", "/perception/detector/image", False),
        ("/perception/**", "/perception/detector/image", True),
        ("**/cuda", "/perception/detector/image/cuda", True),
        ("/perception/**/cuda", "/perception/cuda", True),
        ("/perception/tr*", "/perception/tracks", True),
        ("sensor_msgs/msg/*", "sensor_msgs/msg/Image", True),
    ],
)
def test_glob(pattern, text, expected):
    assert glob_match(pattern, text) is expected


def test_combinators_and_atoms():
    assert _topics({"topic": "/perception/*"}) == ["/perception/tracks", "/perception/objects"]
    assert _topics([{"topic": "/perception/tracks"}, {"message_type": "sensor_msgs/**"}]) == [
        "/perception/tracks",
        "/perception/detector/image/cuda",
        "/sub/lidar/points",
    ]
    assert _topics({"all": [{"within": {"namespace": "/perception"}}, {"not": {"topic": "**/cuda"}}]}) == [
        "/perception/tracks",
        "/perception/objects",
    ]
    assert _topics({"signature": {"entity": "Detector.node", "port": "obj*"}}) == ["/perception/objects"]
    assert _topics({"publisher": "/perception/*"}) == [
        "/perception/tracks",
        "/perception/objects",
        "/perception/detector/image/cuda",
    ]
    assert _topics({"domain": "sub"}) == ["/sub/lidar/points"]
    assert _topics({"compute_unit": ["sub_ecu"]}) == ["/sub/lidar/points"]


def test_topic_names_follow_the_domain_of_the_observer():
    assert _topics({"topic": "/sub/lidar/points"}) == ["/sub/lidar/points"]
    assert _topics({"topic": "/lidar/points"}, domain="sub") == ["/lidar/points"]
    assert _topics({"topic": "/lidar/points"}) == []


def test_topic_names_reach_no_domain_without_a_bridge():
    assert _topics({"topic": "/**"}, domain="other") == []
    assert len(_topics({"domain": "sub"}, domain="other")) == 1


def test_namespace_scopes_derive_from_the_graph():
    # Published inside and read outside; an unread output is no output.
    assert _topics({"outputs_of": {"namespace": "/perception"}}) == ["/perception/tracks"]
    assert _topics({"inputs_of": {"namespace": "/perception"}}) == ["/sub/lidar/points"]
    assert _topics({"inputs_of": {"namespace": "/perception/tracker"}}) == ["/perception/objects"]


def test_instance_scopes_follow_the_declared_ports():
    assert _topics({"outputs_of": {"instance": "perception"}}) == ["/perception/tracks"]
    assert _topics({"inputs_of": {"instance": "perception.*"}}) == ["/perception/objects", "/sub/lidar/points"]
    assert _topics({"within": {"instance": "perception.detector"}}) == ["/perception/objects"]


def test_unmatched_atoms_outside_not_are_reported():
    selection = evaluate(
        parse_selector({"all": [{"topic": "/nothing/*"}, {"not": {"topic": "/neither"}}, {"domain": "main"}]}),
        TABLE,
        "main",
    )
    assert selection.records == []
    assert [atom.describe() for atom in selection.unmatched] == ["topic: /nothing/*"]
    assert selection.unmatched[0].path == "/all/0"


@pytest.mark.parametrize(
    "raw, path",
    [
        ({"topic": "/a", "publisher": "/b"}, ""),
        ({"topics": "/a"}, "/topics"),
        ({"all": [{"within": {"namespace": "perception"}}]}, "/all/0/within/namespace"),
        ({"any": []}, "/any"),
        ({"signature": {"name": "x"}}, "/signature"),
        ([], ""),
    ],
)
def test_selector_faults_carry_their_path(raw, path):
    with pytest.raises(SelectorError) as error:
        parse_selector(raw)
    assert error.value.path == path
