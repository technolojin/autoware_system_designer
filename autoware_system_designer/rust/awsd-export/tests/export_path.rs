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

//! What is read from and written to an export stays inside its tree, and is of a version this tool reads.

use awsd_base::json::{self, JsonStyle};
use awsd_base::{vmap, ErrorKind};
use awsd_export::common::export_layout::ExportLayout;
use awsd_export::structure::json_io::{iter_mode_data, load_system_structure};

fn scratch(name: &str) -> std::path::PathBuf {
    let directory = std::env::temp_dir().join(format!("awsd-export-path-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    directory
}

#[test]
fn test_mode_structure_is_read_from_inside_the_export_tree() {
    let directory = scratch("mode");
    std::fs::write(directory.join("outside.json"), "{}").unwrap();
    let structure_dir = directory.join("structure");
    let modes: Vec<_> = iter_mode_data(&["../outside"], structure_dir.to_str().unwrap(), None).collect();
    std::fs::remove_dir_all(&directory).unwrap();
    assert_eq!(modes.len(), 1);
    assert_eq!(modes[0].as_ref().unwrap_err().kind, ErrorKind::Validation);
}

#[test]
fn test_export_layout_validates_system_name() {
    assert!(ExportLayout::new("/out", "TypeAlpha")
        .unwrap()
        .exports_dir()
        .ends_with("exports/TypeAlpha"));
    assert_eq!(
        ExportLayout::new("/out", "../escape").unwrap_err().kind,
        ErrorKind::Validation
    );
}

#[test]
fn test_structure_of_another_major_version_is_refused() {
    let directory = scratch("version");
    let path = directory.join("default.json");
    let payload = vmap! {"schema_version" => "1.7", "metadata" => vmap!{}, "data" => vmap!{}};
    std::fs::write(&path, json::dumps(&payload, JsonStyle::Default)).unwrap();
    let (loaded, records) = awsd_base::log::capture(|| load_system_structure(path.to_str().unwrap(), None));
    let error = loaded.unwrap_err();
    std::fs::remove_dir_all(&directory).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(error.kind, ErrorKind::Validation);
    assert!(error.message.contains("1.7"), "{}", error.message);
}

/// The reader of the runtime package, beside this package in the repository, states the version it reads.
#[test]
fn test_runtime_reader_reads_the_version_the_designer_writes() {
    let repository = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let reader = repository.join("autoware_system_designer_runtime/autoware_system_designer_runtime/structure.py");
    if !reader.is_file() {
        eprintln!("skipped: the runtime package is not beside the designer");
        return;
    }
    let content = std::fs::read_to_string(&reader).unwrap();
    let stated = regex::Regex::new(r#"(?m)^SCHEMA_VERSION = "(.+)"$"#).unwrap();
    let version = stated.captures(&content).expect("version of the reader");
    assert_eq!(&version[1], awsd_model::model::export_schema::SCHEMA_VERSION);
}
