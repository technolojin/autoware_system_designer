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

//! Logging in the form of the Python builder: `<logger> - <LEVEL> - <message>`.
//!
//! Records below the print level go to stdout and the others to stderr, where each distinct message is
//! reported once: a deployment is resolved once per mode, so a diagnostic about shared design data repeats.
//!
//! With a log file, both streams are written to it and the terminal shows stderr alone: a build prints warnings
//! and errors and keeps the full log beside the build tree.

use std::cell::RefCell;
use std::collections::HashSet;
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Level {
    Debug = 10,
    Info = 20,
    Warning = 30,
    Error = 40,
    Critical = 50,
}

impl Level {
    pub fn name(self) -> &'static str {
        match self {
            Level::Debug => "DEBUG",
            Level::Info => "INFO",
            Level::Warning => "WARNING",
            Level::Error => "ERROR",
            Level::Critical => "CRITICAL",
        }
    }

    /// Level of a name in any case; None for an unknown name.
    pub fn parse(name: &str) -> Option<Level> {
        match name.to_ascii_uppercase().as_str() {
            "DEBUG" => Some(Level::Debug),
            "INFO" => Some(Level::Info),
            "WARNING" | "WARN" => Some(Level::Warning),
            "ERROR" => Some(Level::Error),
            "CRITICAL" | "FATAL" => Some(Level::Critical),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub logger: &'static str,
    pub level: Level,
    pub message: String,
}

struct State {
    /// Records below this level are dropped.
    level: Level,
    /// Records from this level go to stderr, the others to stdout.
    stderr_level: Level,
    /// False until `configure`: only warnings and above are printed, as bare messages on stderr.
    configured: bool,
    /// Messages already written to stderr; made on first use.
    seen_on_stderr: Option<HashSet<(String, Level, String)>>,
    /// File both streams are also written to.
    log_file: Option<File>,
    /// With a log file, whether stdout still reaches the terminal.
    print_stdout: bool,
    /// Text of the line of a record, for a command whose script gave `logging` a formatter of its own.
    formatter: Option<Formatter>,
}

/// Line of a record from its logger, its level and its message.
pub type Formatter = fn(&str, Level, &str) -> String;

/// One of the two output streams of the process.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Stream {
    Stdout,
    Stderr,
}

impl State {
    fn write(&mut self, stream: Stream, line: &str) {
        if let Some(file) = self.log_file.as_mut() {
            let _ = writeln!(file, "{line}");
            let _ = file.flush();
        }
        match stream {
            Stream::Stderr => {
                let _ = writeln!(std::io::stderr(), "{line}");
            }
            Stream::Stdout if self.log_file.is_none() || self.print_stdout => {
                let _ = writeln!(std::io::stdout(), "{line}");
            }
            Stream::Stdout => {}
        }
    }

    /// Bytes as they are, to the log file and to where `write` sends the lines of the stream.
    fn write_bytes(&mut self, stream: Stream, bytes: &[u8]) {
        if let Some(file) = self.log_file.as_mut() {
            let _ = file.write_all(bytes);
            let _ = file.flush();
        }
        match stream {
            Stream::Stderr => {
                let mut stderr = std::io::stderr();
                let _ = stderr.write_all(bytes);
                let _ = stderr.flush();
            }
            Stream::Stdout if self.log_file.is_none() || self.print_stdout => {
                let mut stdout = std::io::stdout();
                let _ = stdout.write_all(bytes);
                let _ = stdout.flush();
            }
            Stream::Stdout => {}
        }
    }
}

static STATE: Mutex<State> = Mutex::new(State {
    level: Level::Warning,
    stderr_level: Level::Warning,
    configured: false,
    seen_on_stderr: None,
    log_file: None,
    print_stdout: false,
    formatter: None,
});

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

thread_local! {
    /// Records captured on this thread instead of being printed; set by `capture`.
    static CAPTURE: RefCell<Option<Vec<Record>>> = const { RefCell::new(None) };
}

/// Send records from `level` up to stdout, and from `stderr_level` up to stderr instead.
pub fn configure(level: Level, stderr_level: Level) {
    let mut state = state();
    state.level = level;
    state.stderr_level = stderr_level;
    state.configured = true;
    state.seen_on_stderr = None;
}

/// Write both streams to a file as well; stdout then reaches the terminal only with `print_stdout`.
pub fn set_log_file(path: &Path, append: bool, print_stdout: bool) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .append(append)
        .truncate(!append)
        .open(path)?;
    let mut state = state();
    state.log_file = Some(file);
    state.print_stdout = print_stdout;
    Ok(())
}

/// Write the line of each record as `formatter` gives it instead of `<logger> - <LEVEL> - <message>`.
pub fn set_formatter(formatter: Formatter) {
    state().formatter = Some(formatter);
}

/// What a child process wrote to its stdout, passed on as it is.
pub fn pipe_out(bytes: &[u8]) {
    state().write_bytes(Stream::Stdout, bytes);
}

/// What a child process wrote to its stderr, passed on as it is.
pub fn pipe_err(bytes: &[u8]) {
    state().write_bytes(Stream::Stderr, bytes);
}

/// A line on stdout that is no log record, such as the progress a command prints.
pub fn print_out(line: impl AsRef<str>) {
    state().write(Stream::Stdout, line.as_ref());
}

/// A line on stderr that is no log record.
pub fn print_err(line: impl AsRef<str>) {
    state().write(Stream::Stderr, line.as_ref());
}

/// Run `work` with the records of this thread collected instead of printed.
pub fn capture<T>(work: impl FnOnce() -> T) -> (T, Vec<Record>) {
    let previous = CAPTURE.with(|c| c.borrow_mut().replace(Vec::new()));
    let result = work();
    let records = CAPTURE
        .with(|c| std::mem::replace(&mut *c.borrow_mut(), previous))
        .unwrap_or_default();
    (result, records)
}

fn emit(logger: &'static str, level: Level, message: String) {
    let captured = CAPTURE.with(|c| match c.borrow_mut().as_mut() {
        Some(records) => {
            records.push(Record {
                logger,
                level,
                message: message.clone(),
            });
            true
        }
        None => false,
    });
    if captured {
        return;
    }
    let mut state = state();
    if level < state.level {
        return;
    }
    if !state.configured {
        state.write(Stream::Stderr, &message);
        return;
    }
    let line = match state.formatter {
        Some(formatter) => formatter(logger, level, &message),
        None => format!("{logger} - {} - {message}", level.name()),
    };
    if level >= state.stderr_level {
        let seen = state.seen_on_stderr.get_or_insert_with(HashSet::new);
        if seen.insert((logger.to_string(), level, message)) {
            state.write(Stream::Stderr, &line);
        }
    } else {
        state.write(Stream::Stdout, &line);
    }
}

/// Logger of one module; its name is the name the Python module logged under, so build logs read the same.
pub struct Logger(&'static str);

impl Logger {
    pub const fn new(name: &'static str) -> Self {
        Logger(name)
    }

    pub fn name(&self) -> &'static str {
        self.0
    }

    pub fn debug(&self, message: impl Into<String>) {
        emit(self.0, Level::Debug, message.into());
    }

    pub fn info(&self, message: impl Into<String>) {
        emit(self.0, Level::Info, message.into());
    }

    pub fn warning(&self, message: impl Into<String>) {
        emit(self.0, Level::Warning, message.into());
    }

    pub fn error(&self, message: impl Into<String>) {
        emit(self.0, Level::Error, message.into());
    }

    /// True when a debug record would be written; guards a message that is costly to build.
    pub fn debug_enabled(&self) -> bool {
        let capturing = CAPTURE.with(|c| c.borrow().is_some());
        capturing || state().level <= Level::Debug
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static LOGGER: Logger = Logger::new("autoware_system_designer.test");

    #[test]
    fn capture_collects_the_records_of_the_thread() {
        let (value, records) = capture(|| {
            LOGGER.warning("first");
            LOGGER.debug("second");
            7
        });
        assert_eq!(value, 7);
        assert_eq!(records.len(), 2);
        assert_eq!(
            records[0],
            Record {
                logger: LOGGER.name(),
                level: Level::Warning,
                message: "first".into()
            }
        );
        assert_eq!(Level::parse("warning"), Some(Level::Warning));
    }
}
