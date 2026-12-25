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

//! A command that keeps what it prints in a log file, and the child processes of such a command.
//!
//! With `--log-file` a command writes stdout and stderr to the file and shows stderr alone on the terminal, so a
//! build prints warnings and errors and keeps the full log beside the build tree. The output of a child process
//! takes the same way, in the order it arrives.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use awsd_base::log;

use crate::args::Stop;
use crate::python::{mkdir_parents, os_error, path_parent, PyError};

/// Help of the `--log-file` option every build command takes.
pub const LOG_FILE_HELP: &str = "File the output is also written to; the terminal then shows errors alone";

/// Help of the `--python` option of a command that runs Python code of a package.
pub const PYTHON_HELP: &str = "Python interpreter that runs the code of the package";

/// The log file among the arguments of a command: the value of the last `--log-file` before a `--`.
fn log_file_argument(arguments: &[String]) -> Option<&str> {
    let mut log_file = None;
    let mut iter = arguments.iter().take_while(|argument| *argument != "--");
    while let Some(argument) = iter.next() {
        if argument == "--log-file" {
            log_file = iter.next().map(String::as_str).or(log_file);
        } else if let Some(value) = argument.strip_prefix("--log-file=") {
            log_file = Some(value);
        }
    }
    log_file
}

/// Start the log file of a command when its arguments name one, before they are parsed: the log then holds a
/// usage error as well. False when the command has none; the exception Python raised when the file cannot be
/// written.
pub fn open_log_file(arguments: &[String]) -> Result<bool, PyError> {
    match log_file_argument(arguments) {
        Some(path) => {
            mkdir_parents(&path_parent(path))?;
            log::set_log_file(Path::new(path), false, false).map_err(|error| os_error(&error, path))?;
            Ok(true)
        }
        None => Ok(false),
    }
}

/// Run a command whose `main` takes its arguments and whether its output is kept in a log file, and gives the
/// number a Python script gave `sys.exit`, or where argument parsing stopped.
pub fn run_command(arguments: &[String], main: impl FnOnce(&[String], bool) -> Result<i32, Stop>) -> ExitCode {
    let tee = match open_log_file(arguments) {
        Ok(tee) => tee,
        Err(error) => return exit_code(uncaught(&error)),
    };
    match main(arguments, tee) {
        Ok(code) => exit_code(code),
        Err(Stop::Help(text)) => {
            log::print_out(text);
            ExitCode::SUCCESS
        }
        Err(Stop::Usage(text)) => {
            log::print_err(text);
            ExitCode::from(2)
        }
    }
}

/// Exit status of a process that gave `sys.exit` a number: its low eight bits.
fn exit_status(code: i32) -> u8 {
    (code & 0xFF) as u8
}

/// Exit code of a command from the number a Python script gave `sys.exit`.
pub fn exit_code(code: i32) -> ExitCode {
    ExitCode::from(exit_status(code))
}

/// An exception nothing catches: the last line of its traceback on stderr, and the exit code of Python.
pub fn uncaught(error: &PyError) -> i32 {
    log::print_err(error.traceback_line());
    1
}

/// Return code of a child as `subprocess` gives it: the exit code, or the negative number of the signal that
/// ended it.
pub fn return_code(status: ExitStatus) -> i32 {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return -signal;
        }
    }
    status.code().unwrap_or(1)
}

/// Pass on what a child writes to one of its streams until the stream ends, in whole lines: a child that writes
/// a line in pieces does not get a line of its other stream in the middle of it.
fn pump_stream(mut stream: impl Read, forward: impl Fn(&[u8])) {
    let mut chunk = [0_u8; 4096];
    let mut pending: Vec<u8> = Vec::new();
    loop {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(count) => {
                pending.extend_from_slice(&chunk[..count]);
                if let Some(end) = pending.iter().rposition(|byte| *byte == b'\n') {
                    forward(&pending[..=end]);
                    pending.drain(..=end);
                }
            }
        }
    }
    if !pending.is_empty() {
        forward(&pending);
    }
}

/// Run a command to its end and give its return code.
///
/// With `tee` the output of the command goes the way of the log: both streams to the log file, stderr to the
/// terminal as well; the command reads no input and a Python child writes without buffering, so the lines of
/// its two streams keep their order. Without it the command writes where this process writes.
pub fn run_with_tee(command: &mut Command, tee: bool) -> std::io::Result<i32> {
    if !tee {
        return command.status().map(return_code);
    }
    if std::env::var_os("PYTHONUNBUFFERED").is_none() {
        command.env("PYTHONUNBUFFERED", "1");
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let (done, pumps) = mpsc::channel::<()>();
    let mut running = 0;
    if let Some(stdout) = child.stdout.take() {
        let done = done.clone();
        std::thread::spawn(move || {
            pump_stream(stdout, log::pipe_out);
            let _ = done.send(());
        });
        running += 1;
    }
    if let Some(stderr) = child.stderr.take() {
        let done = done.clone();
        std::thread::spawn(move || {
            pump_stream(stderr, log::pipe_err);
            let _ = done.send(());
        });
        running += 1;
    }
    let status = child.wait()?;
    // A process the child left behind may hold a stream open: the rest of its output is not waited for.
    for _ in 0..running {
        if pumps.recv_timeout(Duration::from_secs(1)).is_err() {
            break;
        }
    }
    Ok(return_code(status))
}

/// File a Python child writes its result to; removed with this value.
struct ResultFile {
    path: PathBuf,
}

impl ResultFile {
    /// An empty file in the temporary directory that this user alone reads.
    fn create() -> std::io::Result<Self> {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let name = format!("awsd-{}-{}.result", std::process::id(), stamp.as_nanos());
        let path = std::env::temp_dir().join(name);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options.open(&path)?;
        Ok(ResultFile { path })
    }
}

impl Drop for ResultFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Run Python code that works for a command: `<python> -c <code> <result file> <arguments>`.
///
/// The code runs in the working directory and the environment of this process and writes its result to the
/// file its first argument names. Gives the return code of the interpreter and what the code wrote; a code
/// that ends without a result wrote nothing. The error is the exception Python raised had it failed to start a
/// program.
pub fn run_python(python: &str, code: &str, arguments: &[String], tee: bool) -> Result<(i32, String), PyError> {
    let result = ResultFile::create().map_err(|error| os_error(&error, &std::env::temp_dir().to_string_lossy()))?;
    let mut command = Command::new(python);
    command.arg("-c").arg(code).arg(&result.path).args(arguments);
    let code = run_with_tee(&mut command, tee).map_err(|error| os_error(&error, python))?;
    let written = std::fs::read_to_string(&result.path).unwrap_or_default();
    Ok((code, written))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn return_code_of_a_child() {
        assert_eq!(
            run_with_tee(Command::new("sh").args(["-c", "exit 3"]), false).unwrap(),
            3
        );
        assert_eq!(
            run_with_tee(Command::new("sh").args(["-c", "kill -9 $$"]), false).unwrap(),
            -9
        );
        assert_eq!((exit_status(-9), exit_status(2), exit_status(256)), (247, 2, 0));
        assert!(run_with_tee(&mut Command::new("/no/such/program"), false).is_err());
    }

    #[test]
    fn output_of_a_child_is_passed_on_in_lines() {
        /// A stream that gives its content a few bytes at a time.
        struct Pieces(&'static [u8]);
        impl Read for Pieces {
            fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
                let count = self.0.len().min(3).min(buffer.len());
                buffer[..count].copy_from_slice(&self.0[..count]);
                self.0 = &self.0[count..];
                Ok(count)
            }
        }
        let passed = std::cell::RefCell::new(Vec::new());
        pump_stream(Pieces(b"first line\nsecond\n\nno end"), |bytes| {
            passed.borrow_mut().push(bytes.to_vec())
        });
        let passed: Vec<String> = passed
            .borrow()
            .iter()
            .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
            .collect();
        assert_eq!(passed, ["first line\n", "second\n", "\n", "no end"]);
    }

    #[test]
    fn log_file_among_the_arguments() {
        let arguments = |items: &[&str]| -> Vec<String> { items.iter().map(|item| item.to_string()).collect() };
        assert_eq!(
            log_file_argument(&arguments(&["a", "--log-file", "x.log", "b"])),
            Some("x.log")
        );
        assert_eq!(
            log_file_argument(&arguments(&["--log-file=x.log", "--log-file", "y.log"])),
            Some("y.log")
        );
        assert_eq!(log_file_argument(&arguments(&["a", "--", "--log-file", "x.log"])), None);
        assert_eq!(log_file_argument(&arguments(&["a", "--log-file"])), None);
    }

    #[cfg(unix)]
    #[test]
    fn result_of_code_run_for_a_command() {
        // A shell stands in for the interpreter: it runs the code with the result file as `$0`.
        let arguments = ["one".to_string(), "two words".to_string()];
        let code = "printf '%s|%s' \"$1\" \"$2\" > \"$0\"; exit 4";
        let (code, written) = run_python("sh", code, &arguments, false).unwrap();
        assert_eq!((code, written.as_str()), (4, "one|two words"));
        let (code, written) = run_python("sh", "exit 0", &[], false).unwrap();
        assert_eq!((code, written.as_str()), (0, ""));
        let failure = run_python("/no/such/python", "", &[], false).unwrap_err();
        assert_eq!(
            failure.traceback_line(),
            "FileNotFoundError: [Errno 2] No such file or directory: '/no/such/python'"
        );
    }
}
