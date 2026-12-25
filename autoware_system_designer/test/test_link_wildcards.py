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

"""Connection parsing and wildcard pairing tests."""

import pytest

from autoware_system_designer.common.exceptions import SystemDesignerError
from autoware_system_designer.model.links import Connection
from autoware_system_designer.model.wildcards import match_and_pair_wildcard_ports

# ---------------------------------------------------------------------------
# Connection parsing
# ---------------------------------------------------------------------------


def test_connection_stores_declared_kinds():
    conn = Connection(["a.publisher.foo", "b.subscriber.foo"])
    assert (conn.from_port_type, conn.to_port_type) == ("publisher", "subscriber")

    conn = Connection(["b.client.bar", "a.server.bar"])
    assert (conn.from_instance, conn.from_port_type) == ("a", "server")
    assert (conn.to_instance, conn.to_port_type) == ("b", "client")

    conn = Connection(["a.server.baz", "server.baz"])  # boundary export
    assert conn.to_is_external
    assert (conn.from_port_type, conn.to_port_type) == ("server", "server")


def test_connection_rejects_invalid_kind_token():
    with pytest.raises(SystemDesignerError) as excinfo:
        Connection(["a.output.foo", "b.subscriber.foo"])
    assert "E_CONN_PORT_KIND" in str(excinfo.value)


# ---------------------------------------------------------------------------
# Wildcard pairing
# ---------------------------------------------------------------------------


def test_wildcard_substitution_across_slashes():
    sources = {"localization.state": None}
    targets = {".api/localization/state": None}
    pairs = match_and_pair_wildcard_ports("localization.^", ".api/localization/^", sources, targets)
    assert pairs == [("localization.state", ".api/localization/state")]


def test_one_sided_wildcard_skips_the_port_of_the_other_side():
    sources = {"a.diag": None, "aggregator.diag": None}
    targets = {"aggregator.diag": None}
    pairs = match_and_pair_wildcard_ports("*.diag", "aggregator.diag", sources, targets)
    assert pairs == [("a.diag", "aggregator.diag")]


def test_wildcard_pairing_keeps_to_the_given_candidates():
    pub_pairs = match_and_pair_wildcard_ports("provider.^", ".^", {"provider.status": None}, {".status": None})
    assert pub_pairs == [("provider.status", ".status")]
    srv_pairs = match_and_pair_wildcard_ports("provider.^", ".^", {"provider.set_mode": None}, {".set_mode": None})
    assert srv_pairs == [("provider.set_mode", ".set_mode")]
