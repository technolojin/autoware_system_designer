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

//! YAML configuration parser with caching support.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use awsd_base::yaml::{self, Flavor};
use awsd_base::{ospath, pyfmt, Error, Logger, Map, Result, SourceMap, Value};

use crate::common::deployment_config::deploy_config;

static LOGGER: Logger = Logger::new("autoware_system_designer.parser.yaml_parser");

/// Modification time in nanoseconds and size of a file; a cache entry is valid while they match.
type Stamp = (i128, u64);

/// Parsed file content, valid while the file's stamp on disk is unchanged.
struct CacheEntry {
    stamp: Stamp,
    data: Value,
    source_map: SourceMap,
}

/// Why a file could not be parsed: its text is no YAML document, or it could not be read as text.
enum LoadFailure {
    Yaml(String),
    Other(String),
}

/// YAML parser with caching and validation.
pub struct YamlParser {
    pub cache_enabled: bool,
    cache: Mutex<HashMap<String, Arc<CacheEntry>>>,
}

/// Text of the failure of an operation on a file as Python states it: `[Errno 13] Permission denied: '<path>'`.
pub(crate) fn os_error_text(error: &std::io::Error, path: &str) -> String {
    let text = error.to_string();
    let reason = match text.rfind(" (os error ") {
        Some(index) => &text[..index],
        None => text.as_str(),
    };
    match error.raw_os_error() {
        Some(code) => format!("[Errno {code}] {reason}: {}", pyfmt::str_repr(path)),
        None => reason.to_string(),
    }
}

/// Name of the subclass of `OSError` Python raises for the failure of an operation on a file.
pub(crate) fn os_error_class(error: &std::io::Error) -> &'static str {
    match error.raw_os_error() {
        Some(2) => "FileNotFoundError",
        Some(17) => "FileExistsError",
        Some(1 | 13) => "PermissionError",
        Some(21) => "IsADirectoryError",
        Some(20) => "NotADirectoryError",
        Some(4) => "InterruptedError",
        Some(110) => "TimeoutError",
        _ => "OSError",
    }
}

/// Number of continuation bytes the lead byte of a UTF-8 sequence announces; None for a byte that leads none.
fn utf8_sequence_length(lead: u8) -> Option<usize> {
    match lead {
        0x00..=0x7F => Some(0),
        0xC2..=0xDF => Some(1),
        0xE0..=0xEF => Some(2),
        0xF0..=0xF4 => Some(3),
        _ => None,
    }
}

/// Text of the `UnicodeDecodeError` Python raises for bytes that are no UTF-8.
fn utf8_error_text(bytes: &[u8]) -> String {
    let start = match std::str::from_utf8(bytes) {
        Ok(_) => return String::new(),
        Err(error) => error.valid_up_to(),
    };
    let lead = bytes[start];
    let (end, reason) = match utf8_sequence_length(lead) {
        None => (start + 1, "invalid start byte"),
        Some(needed) => {
            // Bounds of the second byte, which are narrower after some lead bytes.
            let (low, high) = match lead {
                0xE0 => (0xA0, 0xBF),
                0xED => (0x80, 0x9F),
                0xF0 => (0x90, 0xBF),
                0xF4 => (0x80, 0x8F),
                _ => (0x80, 0xBF),
            };
            let mut verdict = None;
            for offset in 1..=needed {
                match bytes.get(start + offset) {
                    None => {
                        verdict = Some((bytes.len(), "unexpected end of data"));
                        break;
                    }
                    Some(byte) => {
                        let fits = if offset == 1 {
                            (low..=high).contains(byte)
                        } else {
                            (0x80..=0xBF).contains(byte)
                        };
                        if !fits {
                            verdict = Some((start + offset, "invalid continuation byte"));
                            break;
                        }
                    }
                }
            }
            verdict.unwrap_or((start + 1, "invalid start byte"))
        }
    };
    if end - start == 1 {
        format!("'utf-8' codec can't decode byte 0x{lead:02x} in position {start}: {reason}")
    } else {
        format!(
            "'utf-8' codec can't decode bytes in position {start}-{}: {reason}",
            end - 1
        )
    }
}

/// Text of a file as Python reads it in text mode: UTF-8, with every line ending as a line feed. The error is the
/// text of the exception Python raises.
pub fn read_text(path: &str) -> std::result::Result<String, String> {
    let bytes = std::fs::read(path).map_err(|error| os_error_text(&error, path))?;
    let text = String::from_utf8(bytes).map_err(|error| utf8_error_text(error.as_bytes()))?;
    if text.contains('\r') {
        Ok(text.replace("\r\n", "\n").replace('\r', "\n"))
    } else {
        Ok(text)
    }
}

impl YamlParser {
    /// Initialize YAML parser; without `cache_enabled`, the global configuration tells whether it caches.
    pub fn new(cache_enabled: Option<bool>) -> YamlParser {
        YamlParser {
            cache_enabled: cache_enabled.unwrap_or_else(|| deploy_config().cache_enabled),
            cache: Mutex::new(HashMap::new()),
        }
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<CacheEntry>>> {
        self.cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Modification time and size of the file.
    fn stamp(path: &str) -> std::io::Result<Stamp> {
        let metadata = std::fs::metadata(path)?;
        let modified = metadata.modified()?;
        let nanoseconds = match modified.duration_since(std::time::UNIX_EPOCH) {
            Ok(since) => since.as_nanos() as i128,
            Err(before) => -(before.duration().as_nanos() as i128),
        };
        Ok((nanoseconds, metadata.len()))
    }

    fn cached(&self, path: &str, stamp: Stamp) -> Option<Arc<CacheEntry>> {
        if !self.cache_enabled {
            return None;
        }
        self.cache().get(path).filter(|entry| entry.stamp == stamp).cloned()
    }

    /// Data and source map of one YAML document; a text without a document is an empty mapping.
    fn parse(content: &str) -> std::result::Result<(Value, SourceMap), yaml::YamlError> {
        let (data, source_map) = yaml::load_with_source(content, Flavor::Design)?;
        Ok(match data {
            Value::Null => (Value::Map(Map::new()), source_map),
            data => (data, source_map),
        })
    }

    /// Parsed content of a file, served from the cache while its stamp is unchanged.
    fn load(&self, file_path: &str) -> Result<Arc<CacheEntry>> {
        let path = ospath::pathlib_str(file_path);

        if !ospath::exists(&path) {
            return Err(Error::validation(format!("Configuration file not found: {path}")));
        }

        if !ospath::is_file(&path) {
            return Err(Error::validation(format!("Path is not a file: {path}")));
        }

        let stamp = YamlParser::stamp(&path)
            .map_err(|error| Error::unexpected_class(os_error_class(&error), os_error_text(&error, &path)))?;
        if let Some(entry) = self.cached(&path, stamp) {
            LOGGER.debug(format!("Loading configuration from cache: {path}"));
            return Ok(entry);
        }

        LOGGER.debug(format!("Loading configuration file: {path}"));
        let parsed = read_text(&path)
            .map_err(LoadFailure::Other)
            .and_then(|text| YamlParser::parse(&text).map_err(|error| LoadFailure::Yaml(error.message)));
        let (data, source_map) = match parsed {
            Ok(parsed) => parsed,
            Err(LoadFailure::Yaml(message)) => {
                return Err(Error::validation(format!(
                    "Failed to parse YAML file {path}: {message}"
                )));
            }
            Err(LoadFailure::Other(message)) => {
                return Err(Error::validation(format!(
                    "Failed to read configuration file {path}: {message}"
                )));
            }
        };
        let entry = Arc::new(CacheEntry {
            stamp,
            data,
            source_map,
        });

        if self.cache_enabled {
            self.cache().insert(path, Arc::clone(&entry));
        }
        Ok(entry)
    }

    /// Load YAML configuration file and return (data, source_map).
    ///
    /// source_map keys are JSON-pointer-like YAML paths (e.g. "/parameters/0/value"). Values contain 1-based
    /// line/column. The caller owns the returned data; the cache keeps a private copy.
    pub fn load_config_with_source(&self, file_path: &str) -> Result<(Value, SourceMap)> {
        let entry = self.load(file_path)?;
        Ok((entry.data.clone(), entry.source_map.clone()))
    }

    /// Load YAML configuration from string content and return (data, source_map).
    pub fn load_config_from_string_with_source(&self, content: &str) -> Result<(Value, SourceMap)> {
        YamlParser::parse(content)
            .map_err(|error| Error::validation(format!("Failed to parse YAML content: {}", error.message)))
    }

    /// Load YAML configuration file: the parsed YAML content, which the caller owns.
    ///
    /// Fails with a validation error if the file cannot be read or parsed.
    pub fn load_config(&self, file_path: &str) -> Result<Value> {
        Ok(self.load(file_path)?.data.clone())
    }

    /// Top-level value of a YAML mapping file, read without copying the document; a null when absent.
    pub fn peek(&self, file_path: &str, key: &str) -> Result<Value> {
        let entry = self.load(file_path)?;
        match &entry.data {
            Value::Map(data) => Ok(data.get(key).cloned().unwrap_or(Value::Null)),
            _ => Err(Error::validation(format!("Root of {file_path} is not a mapping"))),
        }
    }

    /// Load YAML configuration from string content.
    ///
    /// Fails with a validation error if the content cannot be parsed.
    pub fn load_config_from_string(&self, content: &str) -> Result<Value> {
        Ok(self.load_config_from_string_with_source(content)?.0)
    }

    /// Clear the configuration cache.
    pub fn clear_cache(&self) {
        self.cache().clear();
        LOGGER.debug("Configuration cache cleared");
    }
}

/// Global parser instance.
pub fn yaml_parser() -> &'static YamlParser {
    static PARSER: OnceLock<YamlParser> = OnceLock::new();
    PARSER.get_or_init(|| YamlParser::new(None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_that_are_no_utf8_are_reported_as_python_reports_them() {
        assert_eq!(
            utf8_error_text(b"a\xffb"),
            "'utf-8' codec can't decode byte 0xff in position 1: invalid start byte"
        );
        assert_eq!(
            utf8_error_text(b"\xe2\x28\xa1"),
            "'utf-8' codec can't decode byte 0xe2 in position 0: invalid continuation byte"
        );
        assert_eq!(
            utf8_error_text(b"\xe2\x82\x28"),
            "'utf-8' codec can't decode bytes in position 0-1: invalid continuation byte"
        );
        assert_eq!(
            utf8_error_text(b"ab\xe2\x82"),
            "'utf-8' codec can't decode bytes in position 2-3: unexpected end of data"
        );
        assert_eq!(
            utf8_error_text(b"\xc3"),
            "'utf-8' codec can't decode byte 0xc3 in position 0: unexpected end of data"
        );
        assert_eq!(
            utf8_error_text(b"\xed\xa0\x80"),
            "'utf-8' codec can't decode byte 0xed in position 0: invalid continuation byte"
        );
        assert_eq!(
            utf8_error_text(b"\xf0\x9f\x98"),
            "'utf-8' codec can't decode bytes in position 0-2: unexpected end of data"
        );
    }

    #[test]
    fn a_text_without_a_document_is_an_empty_mapping() {
        let parser = YamlParser::new(Some(false));
        let (data, source_map) = parser.load_config_from_string_with_source("").unwrap();
        assert_eq!(data, Value::Map(Map::new()));
        assert!(source_map.is_empty());
        assert_eq!(parser.load_config_from_string("~").unwrap(), Value::Map(Map::new()));
    }
}
