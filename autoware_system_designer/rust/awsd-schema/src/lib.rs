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

//! Autoware System Designer builder: schema checks of design files.
//!
//! A design file is checked against the JSON Schema of the format version it declares and against the semantic
//! rules of its entity type; both report [`SchemaIssue`]s.

pub mod format_version;
pub mod issue;
pub mod json_schema_loader;
pub mod jsonschema;
pub mod system_checks;
pub mod yaml_schema;

pub use format_version::{
    check_format_version, get_supported_format_version, parse_format_version, parse_format_version_str,
    SemanticVersion, VersionCheckResult, DESIGN_FORMAT_VERSION,
};
pub use issue::SchemaIssue;
pub use yaml_schema::{get_semantic_checks, validate_against_schema, SemanticCheck};
