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

"""Queue events: a `to_queue` outcome fills a node-owned queue, a `reads` entry binds a reader to it.

Filling is a trigger relation, so the filler's rate reaches the queue and stops
there; reading carries no rate, so the reader keeps the rate of its own trigger.
"""

import pytest

from autoware_system_designer.model.events import Process, QueueEvent


def test_queue_not_found_names_the_queues_filled():
    process = Process("run", ["ns"], {"reads": [{"from_queue": "imu"}]})
    with pytest.raises(ValueError, match="queues filled: imuu"):
        process.set_reads({"imuu": QueueEvent("imuu", ["ns"])})


def test_queue_is_not_a_trigger_condition():
    process = Process("run", ["ns"], {"trigger_conditions": [{"queue": "imu"}], "outcomes": []})
    with pytest.raises(ValueError, match="queue"):
        process.set_condition([process.event], [])


def test_reads_accepts_only_from_queue():
    process = Process("run", ["ns"], {"reads": [{"on_queue": "imu"}]})
    with pytest.raises(ValueError, match="Invalid read type: on_queue"):
        process.set_reads({"imu": QueueEvent("imu", ["ns"])})


def test_queue_id_is_distinct_from_a_process_of_the_same_name():
    filler = Process("imu", ["ns"], {"trigger_conditions": [], "outcomes": [{"to_queue": "imu"}]})
    queues = {}
    filler.set_outcomes([filler.event], [], queues)
    assert queues["imu"].unique_id != filler.event.unique_id
    assert filler.event.actions == [queues["imu"]]
