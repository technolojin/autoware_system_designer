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

//! What the build scripts took from Python itself and a build log or a generated file shows: the text of an
//! exception, a text file as `open` reads it, the paths of `pathlib`, and the time of a log line.

use std::io;
use std::time::{SystemTime, UNIX_EPOCH};

use awsd_base::{ospath, pyfmt};

/// An exception of Python: the name a traceback gives its type, and `str` of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PyError {
    pub kind: &'static str,
    pub message: String,
}

impl PyError {
    pub fn new(kind: &'static str, message: impl Into<String>) -> Self {
        PyError {
            kind,
            message: message.into(),
        }
    }

    pub fn type_error(message: impl Into<String>) -> Self {
        PyError::new("TypeError", message)
    }

    pub fn value_error(message: impl Into<String>) -> Self {
        PyError::new("ValueError", message)
    }

    pub fn recursion_error(message: impl Into<String>) -> Self {
        PyError::new("RecursionError", message)
    }

    /// True for `OSError` and its subclasses.
    pub fn is_os_error(&self) -> bool {
        OS_ERROR_KINDS.contains(&self.kind)
    }

    /// True for `ValueError` and the subclasses a script meets: a JSON text or a byte sequence that cannot be
    /// decoded.
    pub fn is_value_error(&self) -> bool {
        matches!(
            self.kind,
            "ValueError" | "json.decoder.JSONDecodeError" | "UnicodeDecodeError"
        )
    }

    /// Last line of the traceback of the exception when nothing catches it.
    pub fn traceback_line(&self) -> String {
        if self.message.is_empty() {
            self.kind.to_string()
        } else {
            format!("{}: {}", self.kind, self.message)
        }
    }
}

impl std::fmt::Display for PyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

const OS_ERROR_KINDS: [&str; 16] = [
    "OSError",
    "FileNotFoundError",
    "FileExistsError",
    "PermissionError",
    "IsADirectoryError",
    "NotADirectoryError",
    "InterruptedError",
    "ChildProcessError",
    "ProcessLookupError",
    "TimeoutError",
    "BlockingIOError",
    "BrokenPipeError",
    "ConnectionAbortedError",
    "ConnectionRefusedError",
    "ConnectionResetError",
    "ConnectionError",
];

/// Subclass of `OSError` Python raises for an error number of Linux.
fn os_error_kind(errno: i32) -> &'static str {
    match errno {
        2 => "FileNotFoundError",
        17 => "FileExistsError",
        1 | 13 => "PermissionError",
        21 => "IsADirectoryError",
        20 => "NotADirectoryError",
        4 => "InterruptedError",
        10 => "ChildProcessError",
        3 => "ProcessLookupError",
        110 => "TimeoutError",
        11 | 114 | 115 => "BlockingIOError",
        32 | 108 => "BrokenPipeError",
        103 => "ConnectionAbortedError",
        111 => "ConnectionRefusedError",
        104 => "ConnectionResetError",
        _ => "OSError",
    }
}

/// `[Errno 2] No such file or directory` of an error of the operating system.
fn errno_text(error: &io::Error) -> String {
    let text = error.to_string();
    match error.raw_os_error() {
        Some(errno) => {
            let described = text.strip_suffix(&format!(" (os error {errno})")).unwrap_or(&text);
            format!("[Errno {errno}] {described}")
        }
        None => text,
    }
}

/// The `OSError` Python raises for a failed operation on `path`.
pub fn os_error(error: &io::Error, path: &str) -> PyError {
    let kind = error.raw_os_error().map_or("OSError", os_error_kind);
    PyError::new(kind, format!("{}: {}", errno_text(error), pyfmt::str_repr(path)))
}

/// The `OSError` Python raises for a failed operation that takes `source` to `destination`.
pub fn os_error_between(error: &io::Error, source: &str, destination: &str) -> PyError {
    let kind = error.raw_os_error().map_or("OSError", os_error_kind);
    let paths = format!("{} -> {}", pyfmt::str_repr(source), pyfmt::str_repr(destination));
    PyError::new(kind, format!("{}: {paths}", errno_text(error)))
}

/// `bytes.decode("utf-8")`: the text, or the `UnicodeDecodeError` of the first sequence that is no UTF-8.
pub fn decode_utf8(bytes: &[u8]) -> Result<String, PyError> {
    let error = match std::str::from_utf8(bytes) {
        Ok(text) => return Ok(text.to_string()),
        Err(error) => error,
    };
    let start = error.valid_up_to();
    let rest = &bytes[start..];
    let lead = rest[0];
    let continuation = |index: usize| rest.get(index).is_some_and(|byte| byte & 0xC0 == 0x80);
    // How many bytes the lead announces, and the second bytes it allows.
    let (length, second) = match lead {
        0xC2..=0xDF => (2, 0x80..=0xBF),
        0xE0 => (3, 0xA0..=0xBF),
        0xED => (3, 0x80..=0x9F),
        0xE1..=0xEF => (3, 0x80..=0xBF),
        0xF0 => (4, 0x90..=0xBF),
        0xF4 => (4, 0x80..=0x8F),
        0xF1..=0xF3 => (4, 0x80..=0xBF),
        _ => (1, 0x80..=0xBF),
    };
    // The bytes at fault and why: the lead alone, or the lead with the bytes that continue it rightly.
    let (end, reason) = if length == 1 {
        (start + 1, "invalid start byte")
    } else if rest.len() == 1 {
        (bytes.len(), "unexpected end of data")
    } else if !second.contains(&rest[1]) {
        (start + 1, "invalid continuation byte")
    } else if rest.len() == 2 && length > 2 {
        (bytes.len(), "unexpected end of data")
    } else if length > 2 && !continuation(2) {
        (start + 2, "invalid continuation byte")
    } else if rest.len() == 3 && length > 3 {
        (bytes.len(), "unexpected end of data")
    } else {
        (start + 3, "invalid continuation byte")
    };
    let place = if end - start == 1 {
        format!("byte 0x{lead:02x} in position {start}")
    } else {
        format!("bytes in position {start}-{}", end - 1)
    };
    Err(PyError::new(
        "UnicodeDecodeError",
        format!("'utf-8' codec can't decode {place}: {reason}"),
    ))
}

/// `open(path, "r").read()`: the text of a UTF-8 file, with every line ending as a line feed.
pub fn read_text(path: &str) -> Result<String, PyError> {
    let bytes = std::fs::read(path).map_err(|error| os_error(&error, path))?;
    let text = decode_utf8(&bytes)?;
    Ok(if text.contains('\r') {
        text.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        text
    })
}

/// `str(Path(base) / part)`.
pub fn joinpath(base: &str, part: &str) -> String {
    ospath::pathlib_str(&ospath::join2(base, part))
}

/// `Path(path).name`: the last part, empty for the root and for the directory itself.
pub fn path_name(path: &str) -> String {
    let path = ospath::pathlib_str(path);
    if path == "." {
        String::new()
    } else {
        ospath::basename(&path).to_string()
    }
}

/// `str(Path(path).parent)`.
pub fn path_parent(path: &str) -> String {
    let path = ospath::pathlib_str(path);
    match path.rfind('/') {
        None => ".".to_string(),
        Some(index) => {
            let head = &path[..index];
            // Above the first part is the root, which is one slash or two.
            if head.chars().all(|c| c == '/') {
                path[..=index].to_string()
            } else {
                head.to_string()
            }
        }
    }
}

/// `Path(path).stem`: the name without its last suffix.
pub fn path_stem(path: &str) -> String {
    let name = path_name(path);
    match name.rfind('.') {
        Some(index) if index > 0 && index < name.len() - 1 => name[..index].to_string(),
        _ => name,
    }
}

/// `str(Path(path).resolve())`: absolute, with the symbolic links resolved.
pub fn path_resolve(path: &str) -> String {
    ospath::realpath(&ospath::pathlib_str(path))
}

/// `str(Path(path).relative_to(base))` for two paths without `.` parts; None where Python raises `ValueError`
/// because `path` is not below `base`.
pub fn path_relative_to(path: &str, base: &str) -> Option<String> {
    let parts = |text: &str| -> (bool, Vec<String>) {
        let text = ospath::pathlib_str(text);
        (
            text.starts_with('/'),
            text.split('/')
                .filter(|p| !p.is_empty() && *p != ".")
                .map(String::from)
                .collect(),
        )
    };
    let (path_rooted, path_parts) = parts(path);
    let (base_rooted, base_parts) = parts(base);
    if path_rooted != base_rooted || !path_parts.starts_with(&base_parts) {
        return None;
    }
    let rest = &path_parts[base_parts.len()..];
    Some(if rest.is_empty() {
        ".".to_string()
    } else {
        rest.join("/")
    })
}

/// `Path(path).mkdir(parents=True, exist_ok=True)`.
pub fn mkdir_parents(path: &str) -> Result<(), PyError> {
    let path = ospath::pathlib_str(path);
    match std::fs::create_dir(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.raw_os_error() == Some(2) => {
            let parent = path_parent(&path);
            if parent == path {
                return Err(os_error(&error, &path));
            }
            mkdir_parents(&parent)?;
            match std::fs::create_dir(&path) {
                Ok(()) => Ok(()),
                // Something made the directory in the meantime.
                Err(_) if ospath::is_dir(&path) => Ok(()),
                Err(error) => Err(os_error(&error, &path)),
            }
        }
        // The operating system may report another error than the one of a directory that exists.
        Err(_) if ospath::is_dir(&path) => Ok(()),
        Err(error) => Err(os_error(&error, &path)),
    }
}

/// Calendar fields of a time: year, month, day, hour, minute, second.
type Calendar = (i64, u32, u32, u32, u32, u32);

/// The fields of a time in UTC.
fn utc_calendar(seconds: i64) -> Calendar {
    let days = seconds.div_euclid(86400);
    let second_of_day = seconds.rem_euclid(86400) as u32;
    // Days since 0000-03-01, in eras of 400 years.
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_index + 2) / 5 + 1) as u32;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    } as u32;
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (
        year,
        month,
        day,
        second_of_day / 3600,
        second_of_day / 60 % 60,
        second_of_day % 60,
    )
}

/// `%(asctime)s` of `logging` for the present: `2026-01-31 13:05:59,042`, in UTC: the standard library reads no time zone.
pub fn asctime() -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let (year, month, day, hour, minute, second) = utc_calendar(now.as_secs() as i64);
    format!(
        "{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02},{:03}",
        now.subsec_millis()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_of_pathlib() {
        assert_eq!(joinpath("a", "b/c.yaml"), "a/b/c.yaml");
        assert_eq!(joinpath("a/", "/b"), "/b");
        assert_eq!(joinpath(".", "x"), "x");
        assert_eq!(joinpath("a", ""), "a");
        for (path, name, parent, stem) in [
            ("a//b/./c.schema.json", "c.schema.json", "a/b", "c.schema"),
            ("/", "", "/", ""),
            ("/a", "a", "/", "a"),
            ("a", "a", ".", "a"),
            (".", "", ".", ""),
            ("..", "..", ".", ".."),
            ("x/.schema.json", ".schema.json", "x", ".schema"),
            ("x/.json", ".json", "x", ".json"),
            ("x/name.", "name.", "x", "name."),
            ("//a/b", "b", "//a", "b"),
            ("//a", "a", "//", "a"),
        ] {
            assert_eq!(path_name(path), name, "name of {path}");
            assert_eq!(path_parent(path), parent, "parent of {path}");
            assert_eq!(path_stem(path), stem, "stem of {path}");
        }
        assert_eq!(path_relative_to("/a/b", "/a/b").as_deref(), Some("."));
        assert_eq!(path_relative_to("/a/b/c/d", "/a/b").as_deref(), Some("c/d"));
        assert_eq!(path_relative_to("/a/bc", "/a/b"), None);
        assert_eq!(path_relative_to("/a", "/a/b"), None);
    }

    #[test]
    fn errors_of_the_operating_system() {
        let error = io::Error::from_raw_os_error(2);
        let exception = os_error(&error, "/no/such");
        assert_eq!(exception.kind, "FileNotFoundError");
        assert_eq!(exception.message, "[Errno 2] No such file or directory: '/no/such'");
        assert_eq!(
            exception.traceback_line(),
            "FileNotFoundError: [Errno 2] No such file or directory: '/no/such'"
        );
        assert!(exception.is_os_error() && !exception.is_value_error());
        let exception = os_error_between(&io::Error::from_raw_os_error(21), "a.tmp", "a");
        assert_eq!(
            exception.traceback_line(),
            "IsADirectoryError: [Errno 21] Is a directory: 'a.tmp' -> 'a'"
        );
        assert_eq!(os_error(&io::Error::from_raw_os_error(28), "x").kind, "OSError");
    }

    /// The messages of CPython 3.12 for each way a byte sequence fails to be UTF-8.
    #[test]
    fn text_that_is_no_utf8() {
        let message = |bytes: &[u8]| decode_utf8(bytes).unwrap_err().message;
        assert_eq!(decode_utf8("caf\u{e9}".as_bytes()).unwrap(), "caf\u{e9}");
        assert_eq!(
            message(b"ab\xff"),
            "'utf-8' codec can't decode byte 0xff in position 2: invalid start byte"
        );
        assert_eq!(
            message(b"\x80"),
            "'utf-8' codec can't decode byte 0x80 in position 0: invalid start byte"
        );
        assert_eq!(
            message(b"\xc3"),
            "'utf-8' codec can't decode byte 0xc3 in position 0: unexpected end of data"
        );
        assert_eq!(
            message(b"\xc3x"),
            "'utf-8' codec can't decode byte 0xc3 in position 0: invalid continuation byte"
        );
        assert_eq!(
            message(b"\xe3\x81"),
            "'utf-8' codec can't decode bytes in position 0-1: unexpected end of data"
        );
        assert_eq!(
            message(b"\xe3\x81x"),
            "'utf-8' codec can't decode bytes in position 0-1: invalid continuation byte"
        );
        assert_eq!(
            message(b"\xed\xa0\x80"),
            "'utf-8' codec can't decode byte 0xed in position 0: invalid continuation byte"
        );
        assert_eq!(
            message(b"a\xf0\x9f\x98x"),
            "'utf-8' codec can't decode bytes in position 1-3: invalid continuation byte"
        );
        assert_eq!(
            message(b"\xf0\x9f\x98"),
            "'utf-8' codec can't decode bytes in position 0-2: unexpected end of data"
        );
    }

    #[test]
    fn time_of_a_log_line() {
        assert_eq!(utc_calendar(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(utc_calendar(951_782_400), (2000, 2, 29, 0, 0, 0));
        assert_eq!(utc_calendar(1_798_761_599), (2026, 12, 31, 23, 59, 59));
        assert_eq!(utc_calendar(-1), (1969, 12, 31, 23, 59, 59));
        let text = asctime();
        let shape: String = text.chars().map(|c| if c.is_ascii_digit() { '0' } else { c }).collect();
        assert_eq!(shape, "0000-00-00 00:00:00,000");
    }
}
