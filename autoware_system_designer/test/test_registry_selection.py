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

from autoware_system_designer.parser.deployment_parser import normalize_system_name


def test_normalize_system_name_keeps_the_package_qualifier():
    assert normalize_system_name("pkg_b/Tiny.system") == "pkg_b/Tiny"
    assert normalize_system_name("Tiny.system") == "Tiny"
    assert normalize_system_name("/abs/design/Tiny.system.yaml") == "Tiny"
    assert normalize_system_name("design/Tiny.system.yaml") == "Tiny"
