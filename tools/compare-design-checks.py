#!/usr/bin/env python3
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

"""Compare the design file checks of the Python package with those of awsd.

The format version, schema and semantic checks exist twice: in the Python package, which the language
server of the VS Code extension reads, and in awsd. This script runs both over the same design files
and fails when they report different issues for a file.

usage: compare-design-checks.py [path ...]    (default: demo and the test fixtures)
AWSD names an awsd binary to run; without it cargo builds and runs awsd of this checkout.
"""

import json
import os
import re
import subprocess
import sys
from collections import Counter
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(REPO_ROOT / "autoware_system_designer"))

from autoware_system_designer.parser.data_validator import entity_name_decode  # noqa: E402
from autoware_system_designer.parser.yaml_parser import yaml_parser  # noqa: E402
from autoware_system_designer.schema.format_version import check_format_version  # noqa: E402
from autoware_system_designer.schema.json_schema_loader import load_schema  # noqa: E402
from autoware_system_designer.schema.yaml_schema import get_semantic_checks, validate_against_schema  # noqa: E402

VERSION_PATH = "/autoware_system_design_format"
# What awsd adds to the message of an issue: the hint for a file of a newer format and the place in the file.
ADDED = re.compile(r"( \[declared format [^\]]*; upgrade autoware_system_designer\])?( \(source= .*\))?$", re.DOTALL)
# Checks of the linter of awsd alone, reported at a place in the file.
LINTER_ONLY = re.compile(r"Missing required field 'name'$|Entity (name|type) '.*' does not match file ")


def awsd_lint(paths):
    """Result of `awsd lint --format json` over the paths."""
    command = [os.environ["AWSD"]] if os.environ.get("AWSD") else ["cargo", "run", "--quiet", "--release", "--locked"]
    if not os.environ.get("AWSD"):
        command += ["--manifest-path", str(REPO_ROOT / "autoware_system_designer" / "rust" / "Cargo.toml")]
        command += ["--package", "awsd-cli", "--"]
    run = subprocess.run(command + ["lint", "--format", "json", *paths], stdout=subprocess.PIPE, text=True)
    if run.returncode not in (0, 1):  # 1: the lint found errors
        sys.exit(f"awsd lint failed with status {run.returncode}")
    return json.loads(run.stdout)["results"]


def awsd_issues(result):
    """Issues awsd reports at a place of the file, without its own checks: (yaml_path, message)."""
    issues = []
    for entry in result["errors"] + result["warnings"]:
        message = ADDED.sub("", entry["message"])
        if (message != entry["message"] or "yaml_path" in entry) and not LINTER_ONLY.match(message):
            issues.append((entry.get("yaml_path") or None, message))
    return issues


def python_issues(path):
    """Issues of the checks of the Python package for one design file: (yaml_path, message)."""
    config, _ = yaml_parser.load_config_with_source(path)
    raw_version = config.get("autoware_system_design_format") if isinstance(config, dict) else None
    version = check_format_version(raw_version)
    issues = []
    if raw_version is None or not version.compatible or version.newer:
        issues.append((VERSION_PATH, version.message))
    try:
        entity_name_decode(Path(path).stem)
        _, entity_type = entity_name_decode(config["name"])
        format_version = raw_version or "0.2.0"
        schema = load_schema(entity_type, format_version)
    except Exception:
        return issues  # no entity type or no schema: the checks below do not run, in awsd neither
    found = validate_against_schema(
        config, entity_type=entity_type, format_version=format_version, json_schema_dict=schema
    )
    for check in get_semantic_checks(entity_type):
        found.extend(check(config))
    return issues + [(issue.yaml_path or None, issue.message) for issue in found if issue.yaml_path != VERSION_PATH]


def main():
    paths = sys.argv[1:] or ["demo", "autoware_system_designer/test/fixtures"]
    os.chdir(REPO_ROOT)
    results = awsd_lint(paths)
    if not results:
        sys.exit("no design file found")
    differing = 0
    issue_count = 0
    for result in results:
        theirs = Counter(awsd_issues(result))
        try:
            ours = Counter(python_issues(result["file"]))
        except Exception as error:  # a file the Python package cannot load is one awsd reports no place for
            ours = Counter({(None, f"{type(error).__name__}: {error}"): 1}) if theirs else Counter()
        issue_count += sum(ours.values())
        if ours != theirs:
            differing += 1
            print(f"{result['file']}:")
            for issue in sorted(ours - theirs, key=str):
                print(f"  Python only: {issue[1]} (yaml_path={issue[0]})")
            for issue in sorted(theirs - ours, key=str):
                print(f"  awsd only:   {issue[1]} (yaml_path={issue[0]})")
    print(f"{len(results)} design files, {issue_count} issues of the Python checks, {differing} files differ")
    sys.exit(1 if differing else 0)


if __name__ == "__main__":
    main()
