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

//! Naming utilities for the Autoware System Designer system.

use std::sync::OnceLock;

use regex::Regex;
use sha2::{Digest, Sha256};

/// Package whose launch file sets global parameters outside the system design.
pub const GLOBAL_PARAMETER_LOADER_PACKAGE: &str = "autoware_global_parameter_loader";

/// Suffix of a parameter set entity name and of its file stem.
pub const PARAMETER_SET_SUFFIX: &str = ".parameter_set";

fn word_start() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| Regex::new("(.)([A-Z][a-z]+)").expect("pattern"))
}

fn upper_after_lower() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| Regex::new("([a-z0-9])([A-Z])").expect("pattern"))
}

/// Convert PascalCase to snake_case.
pub fn pascal_to_snake(name: &str) -> String {
    if name.is_empty() {
        return String::new();
    }
    // An underscore before an uppercase letter that starts a word of lowercase letters.
    let s1 = word_start().replace_all(name, "${1}_${2}");
    // An underscore before an uppercase letter that follows a lowercase letter or a digit.
    upper_after_lower().replace_all(&s1, "${1}_${2}").to_lowercase()
}

/// Generate a unique identifier string from a namespace and optional suffix components.
///
/// The unique id is `id_` and the first 16 hexadecimal characters of the SHA256 hash of the namespace segments
/// and the components joined by `/`.
///
/// `namespace` holds the ordered namespace segments (already split, no leading slash). `domain` is the
/// communication domain of a namespace that has one, so equal paths of two domains differ; a plain list of
/// segments has the empty domain. `components` are additional name parts appended for specificity; an empty
/// component is skipped. A caller passes `""` for a part that is absent and for one that is the integer 0, and
/// the decimal text of any other integer.
pub fn generate_unique_id<S: AsRef<str>>(namespace: &[S], domain: &str, components: &[&str]) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let prefixed_domain;
    if !domain.is_empty() {
        prefixed_domain = format!("domain:{domain}");
        parts.push(&prefixed_domain);
    }
    parts.extend(namespace.iter().map(AsRef::as_ref));
    parts.extend(components.iter().filter(|component| !component.is_empty()));

    // A stable string representation.
    let raw = parts.join("/");
    let digest = Sha256::digest(raw.as_bytes());
    let mut id = String::from("id_");
    for byte in digest.iter().take(8) {
        id.push_str(&format!("{byte:02x}"));
    }
    id
}

/// `generate_unique_id` for a namespace given as one text instead of a list of segments: every character of
/// the text is a segment of its own, so `/a/b` hashes as `//a///b`.
pub fn generate_unique_id_of_text(namespace: &str, components: &[&str]) -> String {
    let segments: Vec<String> = namespace.chars().map(String::from).collect();
    generate_unique_id(&segments, "", components)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pascal_case_becomes_snake_case() {
        assert_eq!(pascal_to_snake(""), "");
        assert_eq!(pascal_to_snake("PointCloudFilter"), "point_cloud_filter");
        assert_eq!(pascal_to_snake("HTTPServer2Go"), "http_server2_go");
        assert_eq!(pascal_to_snake("already_snake"), "already_snake");
        assert_eq!(pascal_to_snake("Lidar.node"), "lidar.node");
    }

    #[test]
    fn unique_id_hashes_domain_segments_and_components() {
        let empty: [&str; 0] = [];
        assert_eq!(generate_unique_id(&empty, "", &[]), "id_e3b0c44298fc1c14");
        assert_eq!(
            generate_unique_id(&["a", "b"], "", &["port", "", "x"]),
            generate_unique_id(&["a", "b", "port", "x"], "", &[])
        );
        assert_eq!(
            generate_unique_id(&["a"], "main", &[]),
            generate_unique_id(&["domain:main", "a"], "", &[])
        );
        assert_ne!(
            generate_unique_id(&["a"], "main", &[]),
            generate_unique_id(&["a"], "", &[])
        );
        assert_eq!(
            generate_unique_id_of_text("/a", &["instance"]),
            generate_unique_id(&["/", "a", "instance"], "", &[])
        );
    }
}
