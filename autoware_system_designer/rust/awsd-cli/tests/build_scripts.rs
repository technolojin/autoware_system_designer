// Copyright 2026 TIER IV, inc.
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! The build commands of `awsd` that write parameter files, run as a package build runs them: `parameter`,
//! `param-files` and `robot-description`, with and without a log file.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// A directory of its own for one test, emptied when the test starts.
fn test_dir(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join("build_scripts").join(name);
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn awsd(directory: &Path, arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_awsd"))
        .args(arguments)
        .current_dir(directory)
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// The lines of a log with the time of each record replaced by `T`.
fn without_times(log: &str) -> Vec<String> {
    log.lines()
        .map(|line| match line.split_once(" - ") {
            Some((time, rest)) if time.len() == 23 && time.starts_with("20") => format!("T - {rest}"),
            _ => line.to_string(),
        })
        .collect()
}

/// A program that stands in for the Python interpreter: a shell script that gets `-c`, the code and the result
/// file as its first three arguments.
fn stand_in_interpreter(directory: &Path, script: &str) -> String {
    let path = directory.join("interpreter.sh");
    write(&path, &format!("#!/bin/sh\n{script}\n"));
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.to_string_lossy().into_owned()
}

fn python3_is_there() -> bool {
    Command::new("python3")
        .arg("--version")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

const SCHEMA: &str = r##"{
  "properties": {"/**": {"properties": {"ros__parameters": {"type": "object", "properties": {
    "rate": {"type": "number", "default": 10.0},
    "frames": {"type": "array", "default": ["map", "base_link"]},
    "model": {"type": "string", "default": "data/model.onnx"},
    "limits": {"$ref": "#/definitions/limits"},
    "gone": {"$ref": "#/definitions/gone"}
  }}}}},
  "definitions": {"limits": {"type": "object", "properties": {"upper": {"type": "integer", "default": 3}}}}
}"##;

const PARAM_FILE: &str = "/**:\n  ros__parameters:\n    rate: 10.0\n    frames: [map, base_link]\n    model: \
                          $(find-pkg-share probe_pkg)/data/model.onnx\n    limits:\n      upper: 3\n";

#[test]
fn parameter_prints_progress_on_stdout_and_problems_on_stderr() {
    let dir = test_dir("parameter");
    write(&dir.join("schema/node.schema.json"), SCHEMA);
    let output = awsd(
        &dir,
        &["parameter", "schema", "out/config", "--package-name", "probe_pkg"],
    );
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert_eq!(read(&dir.join("out/config/node.param.yaml")), PARAM_FILE);
    assert_eq!(
        without_times(&text(&output.stdout)),
        [
            "T - INFO - Found 1 schema file(s)",
            "T - INFO - Using package name: probe_pkg",
            "T - INFO - Processing schema file: schema/node.schema.json",
            "T - INFO - Generated config file: out/config/node.param.yaml",
            "T - INFO - Successfully processed 1/1 schema files",
        ]
    );
    assert_eq!(
        without_times(&text(&output.stderr)),
        ["T - WARNING - Unresolved $ref '#/definitions/gone' in schema/node.schema.json: no such location"]
    );
}

#[test]
fn parameter_keeps_everything_in_the_log_file() {
    let dir = test_dir("parameter_log");
    write(&dir.join("schema/bad.schema.json"), "{\"properties\": ");
    let arguments = [
        "parameter",
        "schema",
        "out",
        "--log-file",
        "log/latest/parameter_generation.log",
    ];
    let output = awsd(&dir, &arguments);
    assert_eq!(output.status.code(), Some(1));
    let error = "T - ERROR - Error processing schema/bad.schema.json: Expecting value: line 1 column 16 (char 15)";
    // The terminal shows the error alone.
    assert_eq!(text(&output.stdout), "");
    assert_eq!(without_times(&text(&output.stderr)), [error]);
    assert_eq!(
        without_times(&read(&dir.join("log/latest/parameter_generation.log"))),
        [
            "T - INFO - Found 1 schema file(s)",
            "T - INFO - Processing schema file: schema/bad.schema.json",
            error,
            "T - INFO - Successfully processed 0/1 schema files",
        ]
    );
    assert!(!dir.join("out").exists());

    // A usage error is in the log as well, and a run starts the log anew.
    let output = awsd(
        &dir,
        &[
            "parameter",
            "schema",
            "--log-file",
            "log/latest/parameter_generation.log",
        ],
    );
    assert_eq!(output.status.code(), Some(2));
    let log = read(&dir.join("log/latest/parameter_generation.log"));
    assert_eq!(log, text(&output.stderr));
    assert!(
        log.ends_with("awsd parameter: error: the following arguments are required: output_dir\n"),
        "{log}"
    );

    let output = awsd(&dir, &["parameter", "nowhere", "out"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        without_times(&text(&output.stderr)),
        ["T - ERROR - Schema directory does not exist: nowhere"]
    );
}

#[test]
fn param_files_writes_what_the_generator_returns() {
    let dir = test_dir("param_files");
    let result = r#"[["config/a.param.yaml", {"m": [["rate", 2.5], ["names", {"l": ["a", "b"]}], ["text", "x\ny\n"]]}],
                     ["b.param.yaml", {"m": []}]]"#;
    let script = format!("echo \"generator: $4 $5 $6 $7\"\necho problem >&2\ncat > \"$3\" <<'EOF'\n{result}\nEOF");
    let python = stand_in_interpreter(&dir, &script);
    let generator = dir.join("pkg/scripts/generate.py").to_string_lossy().into_owned();
    let package = dir.join("pkg").to_string_lossy().into_owned();
    let config = dir.join("pkg/config/in.yaml").to_string_lossy().into_owned();
    let arguments = [
        "param-files",
        generator.as_str(),
        "share",
        "--package-dir",
        package.as_str(),
        "--python",
        python.as_str(),
        "--outputs",
        "config/a.param.yaml",
        "b.param.yaml",
        "--",
        config.as_str(),
        "/elsewhere/vehicle.yaml",
    ];
    let output = awsd(&dir, &arguments);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    // The generator writes where the command writes, and is told its script, its arguments and their count.
    assert_eq!(
        text(&output.stdout),
        format!("generator: {generator} 2 {config} /elsewhere/vehicle.yaml\n")
    );
    assert_eq!(text(&output.stderr), "problem\n");
    let header =
        "# Generated by autoware_system_designer from scripts/generate.py config/in.yaml vehicle.yaml. Do not \
                  edit.\n";
    assert_eq!(
        read(&dir.join("share/config/a.param.yaml")),
        format!(
            "{header}/**:\n  ros__parameters:\n    rate: 2.5\n    names:\n    - a\n    - b\n    text: |\n      \
             x\n      y\n"
        )
    );
    assert_eq!(
        read(&dir.join("share/b.param.yaml")),
        format!("{header}/**:\n  ros__parameters: {{}}\n")
    );
    assert!(!dir.join("share/b.param.yaml.tmp").exists());

    // With a log file the output of the generator is in the log and its stderr alone on the terminal.
    let mut with_log = arguments.to_vec();
    with_log.splice(1..1, ["--log-file", "log/generate.log"]);
    let output = awsd(&dir, &with_log);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(text(&output.stdout), "");
    assert_eq!(text(&output.stderr), "problem\n");
    let mut lines: Vec<String> = read(&dir.join("log/generate.log")).lines().map(String::from).collect();
    lines.sort();
    assert_eq!(
        lines,
        [
            format!("generator: {generator} 2 {config} /elsewhere/vehicle.yaml"),
            "problem".to_string()
        ]
    );

    // The files must be the declared ones, and nothing is written when they are not.
    std::fs::remove_dir_all(dir.join("share")).unwrap();
    let mut undeclared = arguments.to_vec();
    undeclared[9] = "c.param.yaml";
    let output = awsd(&dir, &undeclared);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        text(&output.stderr),
        format!(
            "problem\n{generator}: generated files differ from the declared outputs (missing: c.param.yaml; \
             undeclared: b.param.yaml)\n"
        )
    );
    assert!(!dir.join("share").exists());
}

#[test]
fn param_files_ends_as_the_generator_ends() {
    let dir = test_dir("param_files_exit");
    let python = stand_in_interpreter(&dir, "echo 'ValueError: no vehicle' >&2\nexit 7");
    let arguments = [
        "param-files",
        "g.py",
        "share",
        "--package-dir",
        ".",
        "--outputs",
        "a.yaml",
        "--python",
        python.as_str(),
    ];
    let output = awsd(&dir, &arguments);
    assert_eq!(output.status.code(), Some(7));
    assert_eq!(text(&output.stderr), "ValueError: no vehicle\n");
    assert!(!dir.join("share").exists());

    // A generator that leaves without an error and without a result ends the command the same way.
    let python = stand_in_interpreter(&dir, "exit 0");
    let arguments = [
        "param-files",
        "g.py",
        "share",
        "--package-dir",
        ".",
        "--outputs",
        "a.yaml",
        "--python",
        python.as_str(),
    ];
    let output = awsd(&dir, &arguments);
    assert_eq!((output.status.code(), text(&output.stderr)), (Some(0), String::new()));
    assert!(!dir.join("share").exists());

    // Parameters the YAML writer does not take stop the command at their file; the files before it are written.
    let result = r#"[["a.yaml", {"m": [["x", 1]]}], ["b.yaml", {"error": ["unrepresentable", "PosixPath('x')"]}]]"#;
    let python = stand_in_interpreter(&dir, &format!("cat > \"$3\" <<'EOF'\n{result}\nEOF"));
    let arguments = [
        "param-files",
        "g.py",
        "share",
        "--package-dir",
        ".",
        "--outputs",
        "a.yaml",
        "b.yaml",
        "--python",
        python.as_str(),
    ];
    let output = awsd(&dir, &arguments);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        text(&output.stderr),
        "yaml.representer.RepresenterError: ('cannot represent an object', PosixPath('x'))\n"
    );
    assert!(dir.join("share/a.yaml").exists() && !dir.join("share/b.yaml").exists());

    let output = awsd(
        &dir,
        &[
            "param-files",
            "g.py",
            "share",
            "--outputs",
            "a.yaml",
            "--python",
            "/no/such/python",
        ],
    );
    assert_eq!(output.status.code(), Some(2));
    assert!(text(&output.stderr).ends_with("error: the following arguments are required: --package-dir\n"));
    let arguments = [
        "param-files",
        "g.py",
        "share",
        "--package-dir",
        ".",
        "--outputs",
        "a.yaml",
        "--python",
        "/no/such/python",
    ];
    let output = awsd(&dir, &arguments);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        text(&output.stderr),
        "FileNotFoundError: [Errno 2] No such file or directory: '/no/such/python'\n"
    );
}

#[test]
fn param_files_runs_a_generator_in_python() {
    if !python3_is_there() {
        eprintln!("python3 is not there: nothing is run");
        return;
    }
    let dir = test_dir("param_files_python");
    write(
        &dir.join("pkg/scripts/crop_box.py"),
        "import sys\n\n\ndef generate(args):\n    print('computing', args)\n    scale = float(args[0])\n    return \
         {'config/crop_box.param.yaml': {'min_x': -1.5 * scale, 'max_x': 0.1 + 0.2, 'negative': True, 'count': 3, \
         'frames': ['a', 'b'], 'note': 'two\\nlines\\n', 'argv0': sys.argv[0], 'module': __name__}}\n",
    );
    let package = dir.join("pkg");
    let arguments = [
        "param-files",
        "scripts/crop_box.py",
        "../share",
        "--package-dir",
        ".",
        "--outputs",
    ];
    let output = awsd(
        &package,
        &[&arguments[..], &["config/crop_box.param.yaml", "--", "2"][..]].concat(),
    );
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout), "computing ['2']\n");
    assert_eq!(
        read(&dir.join("share/config/crop_box.param.yaml")),
        "# Generated by autoware_system_designer from scripts/crop_box.py 2. Do not edit.\n/**:\n  \
         ros__parameters:\n    min_x: -3.0\n    max_x: 0.30000000000000004\n    negative: true\n    count: 3\n    \
         frames:\n    - a\n    - b\n    note: |\n      two\n      lines\n    argv0: generate_param_files.py\n    \
         module: _awsd_param_generator_crop_box\n"
    );

    // An exception of the generator ends the command as it ended the Python script: its traceback, and 1.
    let output = awsd(
        &package,
        &[&arguments[..], &["config/crop_box.param.yaml", "--", "wide"][..]].concat(),
    );
    assert_eq!(output.status.code(), Some(1));
    let stderr = text(&output.stderr);
    assert!(stderr.starts_with("Traceback (most recent call last):\n"), "{stderr}");
    assert!(
        stderr.ends_with("ValueError: could not convert string to float: 'wide'\n"),
        "{stderr}"
    );

    let output = awsd(
        &package,
        &[&arguments[..], &["other.param.yaml", "--", "1"][..]].concat(),
    );
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        text(&output.stderr),
        "scripts/crop_box.py: generated files differ from the declared outputs (missing: other.param.yaml; undeclared: \
         config/crop_box.param.yaml)\n"
    );
}

#[test]
fn robot_description_writes_the_urdf_as_a_literal_block() {
    let dir = test_dir("robot_description");
    // What xacro prints for a document: blank lines and spaces at line ends are in it.
    let document = "<?xml version=\"1.0\" ?>\n<robot name=\"probe\">\n  \n  <link name=\"base_link\"/>  \n</robot>\n";
    let script = format!("echo \"xacro: $4 $5 $6\" >&2\nprintf '%s' '{document}' > \"$3\"");
    let python = stand_in_interpreter(&dir, &script);
    let xacro = dir.join("pkg/urdf/vehicle.xacro").to_string_lossy().into_owned();
    let package = dir.join("pkg").to_string_lossy().into_owned();
    let mapping = format!("config_dir:={package}/config/vehicle_x");
    let arguments = [
        "robot-description",
        xacro.as_str(),
        "share/config/vehicle_x/robot_description.param.yaml",
        "--package-dir",
        package.as_str(),
        mapping.as_str(),
        "scale:=1",
        "scale:=2",
        "--python",
        python.as_str(),
    ];
    let output = awsd(&dir, &arguments);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    // xacro gets each argument once, with the value given last.
    assert_eq!(text(&output.stderr), format!("xacro: {xacro} {mapping} scale:=2\n"));
    assert_eq!(
        read(&dir.join("share/config/vehicle_x/robot_description.param.yaml")),
        "# Generated by autoware_system_designer from urdf/vehicle.xacro config_dir:=config/vehicle_x scale:=1 \
         scale:=2. Do not edit.\n/**:\n  ros__parameters:\n    robot_description: |\n      <?xml version=\"1.0\" \
         ?>\n      <robot name=\"probe\">\n        <link name=\"base_link\"/>\n      </robot>\n"
    );

    let common = [
        "robot-description",
        xacro.as_str(),
        "out.yaml",
        "--package-dir",
        package.as_str(),
        "--python",
    ];
    let output = awsd(&dir, &[&common[..], &[python.as_str(), "plain"][..]].concat());
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        text(&output.stderr),
        "ValueError: xacro argument must be name:=value, got 'plain'\n"
    );

    let failing = stand_in_interpreter(
        &dir,
        "echo 'xacro.XacroException: Undefined substitution argument x' >&2\nexit 1",
    );
    let output = awsd(&dir, &[&common[..], &[failing.as_str()][..]].concat());
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        text(&output.stderr),
        "xacro.XacroException: Undefined substitution argument x\n"
    );
    assert!(!dir.join("out.yaml").exists());
}
