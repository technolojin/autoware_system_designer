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

//! Generated files stay inside the export tree: a name is one path segment or it is refused.

use awsd_base::paths::{export_path, validate_path_segment, validate_path_segment_value};
use awsd_base::{ospath, ErrorKind, Value};

#[test]
fn test_identifier_like_segments_are_joined() {
    assert_eq!(
        export_path("/out", &["Deploy_1", "main-ecu", "x.launch.xml"]).unwrap(),
        ospath::join("/out", &["Deploy_1", "main-ecu", "x.launch.xml"])
    );
    assert_eq!(
        validate_path_segment("TypeAlpha.parameter_set", "name").unwrap(),
        "TypeAlpha.parameter_set"
    );
}

#[test]
fn test_segments_that_leave_or_hide_in_the_tree_are_rejected() {
    for (segment, repr) in [
        ("..", "'..'"),
        (".", "'.'"),
        ("", "''"),
        ("a/b", "'a/b'"),
        ("a\\b", "'a\\\\b'"),
        ("/abs", "'/abs'"),
        ("a\nb", "'a\\nb'"),
        ("a\n", "'a\\n'"),
        (".hidden", "'.hidden'"),
        ("-x", "'-x'"),
    ] {
        let error = export_path("/out", &["ok", segment]).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Validation, "{segment:?}");
        assert_eq!(error.message, format!("name is not usable as a path segment: {repr}"));
    }
    // A segment that is no string.
    for (segment, repr) in [(Value::Null, "None"), (Value::Int(3), "3")] {
        let error = validate_path_segment_value(&segment, "name").unwrap_err();
        assert_eq!(error.kind, ErrorKind::Validation);
        assert_eq!(error.message, format!("name is not usable as a path segment: {repr}"));
    }
    assert_eq!(validate_path_segment_value(&Value::from("ok"), "name").unwrap(), "ok");
}

#[test]
fn the_message_names_what_the_segment_is() {
    let error = validate_path_segment("../escape", "system name").unwrap_err();
    assert_eq!(
        error.message,
        "system name is not usable as a path segment: '../escape'"
    );
}
