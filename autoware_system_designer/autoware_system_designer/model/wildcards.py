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

"""Wildcard patterns of connections: which port keys two patterns pair."""

import re
from functools import lru_cache
from typing import Any, Dict, List, Mapping, Tuple

from autoware_system_designer.model.links import Connection

WILDCARDS = Connection.WILDCARDS


def has_wildcard(text: str) -> bool:
    return any(c in text for c in WILDCARDS)


@lru_cache(maxsize=None)
def _compile_pattern(pattern: str) -> Tuple[re.Pattern, Tuple[str, ...]]:
    """Regex of a pattern and the wildcard character of each capture group, in order."""
    parts: List[str] = []
    kinds: List[str] = []
    literal_start = 0
    for idx, char in enumerate(pattern):
        if char in WILDCARDS:
            parts.append(re.escape(pattern[literal_start:idx]))
            parts.append("(.*?)")
            kinds.append(char)
            literal_start = idx + 1
    parts.append(re.escape(pattern[literal_start:]))
    return re.compile("".join(parts)), tuple(kinds)


def match_and_pair_wildcard_ports(
    source_pattern: str,
    target_pattern: str,
    source_ports: Mapping[str, Any],
    target_ports: Mapping[str, Any],
) -> List[tuple[str, str]]:
    """Return (source_key, target_key) pairs honoring wildcard usage.

    Rules:
    - One side has a wildcard => every match of that side pairs with the other side's port,
      except a match naming the same instance port as the other side.
    - Both sides have wildcards => source captures are substituted into the target pattern.

    The wildcards *, ^ and + all match any character sequence; distinct characters
    let a target pattern place each capture of the source pattern.
    """
    source_regex, _ = _compile_pattern(source_pattern)
    target_regex, _ = _compile_pattern(target_pattern)
    src_matches = [key for key in source_ports if source_regex.fullmatch(key)]
    tgt_matches = [key for key in target_ports if target_regex.fullmatch(key)]
    if not src_matches or not tgt_matches:
        return []

    src_wc = has_wildcard(source_pattern)
    tgt_wc = has_wildcard(target_pattern)

    if src_wc and not tgt_wc:
        return [(s, t) for s in sorted(src_matches) for t in tgt_matches if s != t]
    if tgt_wc and not src_wc:
        return [(s, t) for s in src_matches for t in sorted(tgt_matches) if s != t]

    targets = set(tgt_matches)
    pairs: List[tuple[str, str]] = []
    for s in src_matches:
        t = _apply_wildcard_substitution(source_pattern, target_pattern, s)
        if t in targets:
            pairs.append((s, t))
    return pairs


def _apply_wildcard_substitution(source_pattern: str, target_pattern: str, matched_name: str) -> str:
    """Substitute wildcard captures from a matched source key into target pattern.

    Each capture of the source pattern fills the next wildcard of the same character
    in the target pattern; a target wildcard without a capture stays as written.

    Example:
      source: "input.*_^" matched against "input.pcl_upper_right"
      target: "^.input.*"
      result: "upper_right.input.pcl"
    """
    source_regex, kinds = _compile_pattern(source_pattern)
    match = source_regex.fullmatch(matched_name)
    if not match:
        return matched_name

    captures: Dict[str, List[str]] = {char: [] for char in WILDCARDS}
    for kind, value in zip(kinds, match.groups()):
        captures[kind].append(value)

    used = {char: 0 for char in WILDCARDS}
    result: List[str] = []
    for char in target_pattern:
        if char in WILDCARDS and used[char] < len(captures[char]):
            result.append(captures[char][used[char]])
            used[char] += 1
        else:
            result.append(char)
    return "".join(result)
