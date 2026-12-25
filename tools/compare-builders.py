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

"""Build the same designs with the Python builder and with awsd, and compare what they write.

Both builders write to the same output path, one after the other, so a path that a generated file holds is
the same in both trees. A reference set is a design package (collected as CMake collects it) or the fixture
cases of the golden tests.

    compare-builders.py package <package_dir> <target>... [--install-prefix DIR] [--workspace-root DIR]
    compare-builders.py fixtures [<case>...]

Without --awsd only the Python builder runs: its trees are kept under --keep and its build time is printed.
"""

import argparse
import filecmp
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REPO_DIR = Path(__file__).resolve().parent.parent
PACKAGE_DIR = REPO_DIR / "autoware_system_designer"
SCRIPT_DIR = PACKAGE_DIR / "script"
TEST_DIR = PACKAGE_DIR / "test"


def _python_env(strict: bool) -> dict:
    env = dict(os.environ, PYTHONPATH=f"{PACKAGE_DIR}:{os.environ.get('PYTHONPATH', '')}")
    env["AUTOWARE_SYSTEM_DESIGNER_STRICT"] = "1" if strict else "0"
    env.setdefault("AUTOWARE_SYSTEM_DESIGNER_PRINT_LEVEL", "ERROR")
    return env


class Builder:
    """One of the two builders: the command of each of its steps."""

    def __init__(self, name: str, awsd: str | None):
        self.name = name
        self.awsd = awsd

    def collect(self, arguments: list) -> list:
        if self.awsd:
            return [self.awsd, "collect", *arguments]
        return [sys.executable, str(SCRIPT_DIR / "collect_system_design_manifests.py"), *arguments]

    def deploy(self, arguments: list) -> list:
        if self.awsd:
            return [self.awsd, "deploy", *arguments]
        return [sys.executable, str(SCRIPT_DIR / "deployment_process.py"), *arguments]


def _run(command: list, log: Path, strict: bool) -> tuple[int, float]:
    """Run a step; its stdout goes to <log>.out and its stderr to <log>.err."""
    start = time.monotonic()
    with open(f"{log}.out", "wb") as out_file, open(f"{log}.err", "wb") as err_file:
        process = subprocess.run([str(c) for c in command], stdout=out_file, stderr=err_file, env=_python_env(strict))
    return process.returncode, time.monotonic() - start


def _move(source: Path, destination: Path) -> None:
    if destination.exists():
        shutil.rmtree(destination)
    destination.parent.mkdir(parents=True, exist_ok=True)
    if source.exists():
        shutil.move(str(source), str(destination))
    else:
        destination.mkdir()


def _differences(left: Path, right: Path, prefix: str = "") -> list:
    """Paths that differ between two trees, with what differs."""
    found = []
    comparison = filecmp.dircmp(left, right)
    found += [f"only python: {prefix}{name}" for name in sorted(comparison.left_only)]
    found += [f"only awsd:   {prefix}{name}" for name in sorted(comparison.right_only)]
    for name in sorted(comparison.common_files):
        if not filecmp.cmp(left / name, right / name, shallow=False):
            found.append(f"differs:     {prefix}{name}")
        elif (left / name).stat().st_mode != (right / name).stat().st_mode:
            found.append(f"file mode:   {prefix}{name}")
    for name in sorted(comparison.common_dirs):
        found += _differences(left / name, right / name, f"{prefix}{name}/")
    return found


def _count_files(root: Path) -> int:
    return sum(len(files) for _, _, files in os.walk(root))


class Comparison:
    """Runs of both builders over the steps of one reference set, and the differences found."""

    def __init__(self, awsd: str | None, keep: Path, max_listed: int):
        self.builders = [Builder("python", None)] + ([Builder("awsd", awsd)] if awsd else [])
        self.keep = keep
        self.max_listed = max_listed
        self.failed = False

    def step(self, label: str, command_of, work: Path, output: Path, strict: bool = True, expect_failure=False):
        """Run one step with each builder, writing to *output*, and compare the trees and the exit codes."""
        codes = {}
        for builder in self.builders:
            if output.exists():
                shutil.rmtree(output)
            log = self.keep / builder.name / label
            log.parent.mkdir(parents=True, exist_ok=True)
            code, seconds = _run(command_of(builder), log, strict)
            codes[builder.name] = code
            kept = self.keep / builder.name / label
            _move(output, kept)
            print(f"[{label}] {builder.name}: exit {code}, {seconds:.2f} s, {_count_files(kept)} files")
            if (code != 0) != expect_failure and builder.name == "python":
                print(f"[{label}] python builder: unexpected exit code, see {log}.err")
                self.failed = True
        if len(self.builders) < 2:
            return
        if codes["python"] != codes["awsd"]:
            print(f"[{label}] exit codes differ: {codes}")
            self.failed = True
        found = _differences(self.keep / "python" / label, self.keep / "awsd" / label)
        for stream in ("out", "err"):
            logs = [self.keep / name / f"{label}.{stream}" for name in ("python", "awsd")]
            if not filecmp.cmp(*logs, shallow=False):
                found.append(f"std{stream} differs: {logs[0]} {logs[1]}")
        if found:
            self.failed = True
            print(f"[{label}] {len(found)} difference(s):")
            for line in found[: self.max_listed]:
                print(f"  {line}")
            if len(found) > self.max_listed:
                print(f"  ... {len(found) - self.max_listed} more")
        else:
            print(f"[{label}] identical")


def compare_package(args, comparison: Comparison) -> None:
    package_dir = Path(args.package_dir).resolve()
    workspace_root = Path(args.workspace_root).resolve() if args.workspace_root else None
    with tempfile.TemporaryDirectory(prefix="awsd-compare-") as directory:
        work = Path(directory)
        manifests = work / "manifests"
        collect_arguments = [package_dir, manifests]
        if args.install_prefix:
            collect_arguments += [Path(args.install_prefix).resolve()]
        else:
            collect_arguments += [work / "none", "--package-map-mode", "source"]
        if workspace_root:
            collect_arguments += ["--anchor", workspace_root, "--workspace-root", workspace_root]
        comparison.step("collect", lambda builder: builder.collect(collect_arguments), work, manifests)
        # Both builders deploy from the manifests the Python collector wrote.
        shutil.copytree(comparison.keep / "python" / "collect", manifests)
        workspace_yaml = package_dir / "workspace.yaml"
        for target in args.targets:
            target_path = package_dir / "deployment" / f"{target}.yaml"
            target_argument = target_path if target_path.is_file() else target
            output = work / "output"
            deploy_arguments = [target_argument, manifests, output]
            if workspace_yaml.is_file():
                deploy_arguments.append(workspace_yaml)
            deploy_arguments += ["--package", package_dir.name]
            comparison.step(target, lambda builder: builder.deploy(deploy_arguments), work, output)


def compare_fixtures(args, comparison: Comparison) -> None:
    sys.path.insert(0, str(TEST_DIR))
    from pipeline_harness import stage_case, write_manifests  # noqa: PLC0415
    from test_pipeline_golden import CASES  # noqa: PLC0415

    # Fixture cases share one fixed root, so a path a generated file holds is the same for both builders.
    with tempfile.TemporaryDirectory(prefix="awsd-compare-") as directory:
        for case in args.cases or sorted(CASES):
            target, _modes = CASES[case]
            work = Path(directory) / case
            work.mkdir()
            workspace = stage_case(case, work)
            manifests = work / "manifests"
            write_manifests(workspace, manifests)
            target_path = workspace / target
            output = work / "out"
            deploy_arguments = [target_path if target_path.exists() else target, manifests, output]
            comparison.step(case, lambda builder: builder.deploy(deploy_arguments), work, output, strict=False)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--awsd", default=None, help="awsd binary; only the Python builder runs without it")
    parser.add_argument("--keep", default=None, help="Directory the trees and logs of both builders are kept in")
    parser.add_argument("--max-listed", type=int, default=40, help="Differences listed per step")
    subparsers = parser.add_subparsers(dest="reference", required=True)
    package = subparsers.add_parser("package", help="Targets of a design package")
    package.add_argument("package_dir")
    package.add_argument("targets", nargs="+", help="<name>.deployments of the package, or a system name")
    package.add_argument("--install-prefix", default=None, help="Install prefix of the package; source mode without")
    package.add_argument("--workspace-root", default=None, help="Colcon workspace root, also the manifest anchor")
    fixtures = subparsers.add_parser("fixtures", help="Fixture cases of the golden tests")
    fixtures.add_argument("cases", nargs="*")
    args = parser.parse_args()

    keep = Path(args.keep).resolve() if args.keep else Path(tempfile.mkdtemp(prefix="awsd-compare-kept-"))
    comparison = Comparison(args.awsd, keep, args.max_listed)
    if args.reference == "package":
        compare_package(args, comparison)
    else:
        compare_fixtures(args, comparison)
    print(f"kept: {keep}")
    return 1 if comparison.failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
