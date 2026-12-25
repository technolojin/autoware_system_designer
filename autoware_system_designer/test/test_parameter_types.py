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

"""Declared parameter types reach the launcher: a string stays a string, untyped text is read as YAML."""

import pytest
import yaml

from autoware_system_designer.common.parameter_types import (
    escape_launch_substitutions,
    is_launch_text,
    read_untyped_text,
    to_launch_arg_attr,
    to_launch_param_attr,
)
from autoware_system_designer.model.parameters import Parameter

_YAML_MISREAD = ["123", "off", "1.10", "012", "1:30", "2026-01-02", "null", "", "[a, b]", "it's: x"]


@pytest.mark.parametrize("text", _YAML_MISREAD)
def test_string_misread_by_yaml_is_marked_as_text(text):
    assert is_launch_text(text, "string")
    assert to_launch_param_attr(text, "string") == text


def test_plain_string_needs_no_mark():
    assert not is_launch_text("base_link", "string")
    assert not is_launch_text("/map/pointcloud_map_loader", "string")


def test_string_with_substitution_is_marked_as_text():
    assert is_launch_text("$(var vehicle_id)", "string")


def test_other_types_are_never_text():
    assert not is_launch_text("$(var rate)", "double")
    assert not is_launch_text("$(var anything)", None)
    assert not is_launch_text(["123"], "string_array")


def test_native_value_of_string_type_is_emitted_as_text():
    assert to_launch_param_attr(123, "string") == "123"
    assert is_launch_text(123, "string")


def test_double_array_elements_are_all_floats():
    assert yaml.safe_load(to_launch_param_attr([1, 2.5], "double_array")) == [1.0, 2.5]
    assert all(isinstance(e, float) for e in yaml.safe_load(to_launch_param_attr([1, 2], "double_array")))


def test_string_array_elements_stay_strings():
    value = ["123", "off", "a, b"]
    assert yaml.safe_load(to_launch_param_attr(value, "string_array")) == value


def test_launch_arg_text():
    assert to_launch_arg_attr(True) == "true"
    assert to_launch_arg_attr(1e-05) == "0.00001"
    assert to_launch_arg_attr("off") == "off"
    assert yaml.safe_load(to_launch_arg_attr(["a", "b"])) == ["a", "b"]


@pytest.mark.parametrize(
    "text, value, data_type",
    [
        ("true", True, "bool"),
        ("off", False, "bool"),
        ("-1.1", -1.1, "double"),
        ("012", 10, "int"),
        ("base_link", "base_link", "string"),
        ("", "", "string"),
        ("null", "null", "string"),
        ("$(var x)", "$(var x)", None),
        ("${input a}", "${input a}", None),
        ("[a, b]", "[a, b]", None),
        ('{a: ""}', '{a: ""}', "string"),
        ("{a: $(var x)}", "{a: $(var x)}", "string"),
        ("a: ${input b}", "a: ${input b}", "string"),
        ("[a, $(var x)]", "[a, $(var x)]", None),
        ("$(eval \"{'a': 1}['$(var k)']\")", "$(eval \"{'a': 1}['$(var k)']\")", None),
        ("${input a: b}", "${input a: b}", None),
        ("{d: 2024-13-01, u: $(var u)}", "{d: 2024-13-01, u: $(var u)}", "string"),
        ("[2024-02-30, $(var x)]", "[2024-02-30, $(var x)]", None),
        ("2024-13-01", "2024-13-01", "string"),
    ],
)
def test_untyped_text_is_read_as_launch_reads_it(text, value, data_type):
    assert read_untyped_text(text) == (value, data_type)
    param = Parameter("p", text)
    assert (param.value, param.data_type) == (value, data_type)


def test_declared_string_is_not_rewritten():
    for text in _YAML_MISREAD + ["1e-3", "true"]:
        param = Parameter("p", text, "string")
        assert (param.value, param.data_type) == (text, "string")


def test_escaped_text_keeps_its_backslashes():
    assert escape_launch_substitutions(r"^\d+$(var a)") == r"^\\d+\$(var a)"


def test_plain_exponent_notation_is_a_float_and_quoted_is_text():
    from autoware_system_designer.parser.yaml_parser import yaml_parser

    data = yaml_parser.load_config_from_string(
        'plain: 1e-8\nno_sign: 1.5e3\nupper: -2E+3\nquoted: "1e-8"\nword: v1e5\nlisted: [1e-3, 2.0]\n'
    )
    assert data == {
        "plain": 1e-08,
        "no_sign": 1500.0,
        "upper": -2000.0,
        "quoted": "1e-8",
        "word": "v1e5",
        "listed": [0.001, 2.0],
    }


def test_untyped_exponent_text_is_a_float():
    assert read_untyped_text("1e-3") == (0.001, "double")
    assert read_untyped_text("1.5e3") == (1500.0, "double")
    assert read_untyped_text("v1e5") == ("v1e5", "string")
    param = Parameter("p", "1e-3", "string")
    assert (param.value, param.data_type) == ("1e-3", "string")
