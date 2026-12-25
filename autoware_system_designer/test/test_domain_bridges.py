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

"""Domain bridges: what the parser builds and the declaration checks of a design file."""

import itertools

import pytest
import yaml

from autoware_system_designer.common.exceptions import ValidationError
from autoware_system_designer.model.config import DomainBridge
from autoware_system_designer.parser.data_parser import ConfigParser
from autoware_system_designer.schema.yaml_schema import get_semantic_checks

BRIDGE_SYSTEM = """\
autoware_system_design_format: 0.5.0

name: Probe.system

communication_domains:
  - name: main
    id: 1
    prefix: /main
  - name: mrm
    id: 3
    prefix: /mrm
  - name: free

compute_units:
  - name: main_ecu
    communication_domain: main
  - name: mrm_ecu
    communication_domain: mrm
  - name: remote_ecu
    kind: offboard
    communication_domain: main

domain_bridges:
  - name: mrm_bridge
    type: ros2_domain_bridge
    compute_unit: main_ecu
    domains: [main, mrm]

components:
  - name: a
    entity: A.node
    compute_unit: main_ecu

connections: []
"""


_parse_count = itertools.count()


def _parse(tmp_path, text=BRIDGE_SYSTEM):
    # One file per parse: the YAML cache keys a file on its size and modification time.
    path = tmp_path / f"parse{next(_parse_count)}" / "Probe.system.yaml"
    path.parent.mkdir()
    path.write_text(text)
    return ConfigParser().parse_entity_file(str(path))


def _system_issues(text: str):
    config = yaml.safe_load(text)
    issues = []
    for check in get_semantic_checks("system"):
        issues.extend(check(config))
    return [issue for issue in issues if issue.yaml_path != "/autoware_system_design_format"]


def test_parser_builds_typed_domain_bridges(tmp_path):
    config = _parse(tmp_path)
    assert config.domain_bridges == [
        DomainBridge(name="mrm_bridge", type="ros2_domain_bridge", compute_unit="main_ecu", domains=["main", "mrm"])
    ]
    assert _system_issues(BRIDGE_SYSTEM) == []


@pytest.mark.parametrize(
    "old, new, path",
    [
        ("domains: [main, mrm]", "domains: [main]", "/domain_bridges/0/domains"),
        ("domains: [main, mrm]", "domains: [main, main]", "/domain_bridges/0/domains"),
        ("    compute_unit: main_ecu\n    domains", "    domains", "/domain_bridges/0"),
        ("name: mrm_bridge", "name: MrmBridge", "/domain_bridges/0/name"),
    ],
)
def test_malformed_bridge_is_rejected_by_schema(tmp_path, old, new, path):
    with pytest.raises(ValidationError) as excinfo:
        _parse(tmp_path, BRIDGE_SYSTEM.replace(old, new))
    assert path in str(excinfo.value)


def test_undeclared_references_of_a_bridge_are_issues():
    text = BRIDGE_SYSTEM.replace("domains: [main, mrm]", "domains: [main, ghost]").replace(
        "    compute_unit: main_ecu\n    domains", "    compute_unit: lost_ecu\n    domains"
    )
    issues = _system_issues(text)
    assert [issue.yaml_path for issue in issues] == ["/domain_bridges/0/domains", "/domain_bridges/0/compute_unit"]
    assert "ghost" in issues[0].message and "lost_ecu" in issues[1].message
