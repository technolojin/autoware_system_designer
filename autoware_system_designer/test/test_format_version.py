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

import pytest

from autoware_system_designer.schema import format_version
from autoware_system_designer.schema.format_version import check_format_version, parse_format_version


@pytest.fixture
def supported_0_4_1(monkeypatch):
    monkeypatch.setattr(format_version, "_SUPPORTED", parse_format_version("0.4.1"))


@pytest.mark.parametrize(
    "declared, compatible, newer",
    [
        ("0.3.0", True, False),
        ("0.4.0", True, False),
        ("0.4.1", True, False),
        ("0.4.2", True, True),
        ("0.5.0", True, True),
        ("1.0.0", False, False),
        ("v0.4.1", True, False),
        ("V0.4.2", True, True),
        (" 0.4.1 ", True, False),
    ],
)
def test_newer_minor_or_patch_is_flagged(supported_0_4_1, declared, compatible, newer):
    result = check_format_version(declared)

    assert (result.compatible, result.newer) == (compatible, newer)
