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

"""E/E architecture: what the parser rejects in a variant."""

import pytest

from autoware_system_designer.common.exceptions import ValidationError
from autoware_system_designer.parser.data_parser import ConfigParser

VARIANT = """\
autoware_system_design_format: 0.5.0

name: Bench_lite.ee_architecture

base: Bench.ee_architecture

remove:
  devices:
    - name: ecu_b

override:
  devices:
    - name: ecu_a
      interfaces:
        - {name: mgbe0, network: control, address: 10.0.1.1}
      environments:
        - {name: host, daemon_port: 8781}
        - {name: box, kind: container, daemon_port: 8782}
  bindings:
    - {compute_unit: sub_ecu, environment: ecu_a/box}
"""


def test_variant_keeps_fields_under_override(tmp_path):
    text = VARIANT.replace("override:\n  devices:", "devices:").replace("\n  bindings:", "\noverride:\n  bindings:")
    path = tmp_path / "Bench_lite.ee_architecture.yaml"
    path.write_text(text)
    with pytest.raises(ValidationError) as excinfo:
        ConfigParser().parse_entity_file(str(path))
    assert "must be under 'override'" in str(excinfo.value) or "Schema validation failed" in str(excinfo.value)
