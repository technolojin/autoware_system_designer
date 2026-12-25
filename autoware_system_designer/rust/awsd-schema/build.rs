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

//! Embeds the JSON Schema files of the design format into the crate.
//!
//! The files stay in the Python package (`autoware_system_designer/schema/<version>/<entity_type>.json`); this
//! script lists them into a table of `(version, entity_type, text)` the loader reads.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let schema_dir = manifest_dir.join("../../autoware_system_designer/schema");
    let schema_dir = schema_dir
        .canonicalize()
        .unwrap_or_else(|e| panic!("{}: {e}", schema_dir.display()));
    println!("cargo:rerun-if-changed={}", schema_dir.display());

    let mut entries: Vec<(String, String, PathBuf)> = Vec::new();
    for version_dir in sorted_entries(&schema_dir) {
        if !version_dir.is_dir() {
            continue;
        }
        println!("cargo:rerun-if-changed={}", version_dir.display());
        let version = file_name(&version_dir);
        for file in sorted_entries(&version_dir) {
            if file.is_file() && file.extension().map_or(false, |extension| extension == "json") {
                println!("cargo:rerun-if-changed={}", file.display());
                let entity_type = file
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
                    .unwrap_or_default();
                entries.push((version.clone(), entity_type, file));
            }
        }
    }

    let mut table = String::from(
        "/// Schema files of the design format: version folder, entity type, text of the file.\n\
         pub static SCHEMA_FILES: &[(&str, &str, &str)] = &[\n",
    );
    for (version, entity_type, file) in &entries {
        table.push_str(&format!(
            "    ({version:?}, {entity_type:?}, include_str!({:?})),\n",
            file.display().to_string()
        ));
    }
    table.push_str("];\n");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    fs::write(out_dir.join("schema_files.rs"), table).expect("write schema_files.rs");
}

fn sorted_entries(dir: &Path) -> Vec<PathBuf> {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .collect();
    entries.sort();
    entries
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}
