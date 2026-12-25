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

//! `$(command ...)` in a resolved value: left as written and recorded once.

use awsd_base::vlist;
use awsd_build::builder::parameters::parameter_resolver::ParameterResolver;
use indexmap::IndexMap;

#[test]
fn test_command_substitution_is_recorded_once_and_shared_by_copies() {
    let resolver = ParameterResolver::new(&vlist![], &IndexMap::new()).expect("resolver");
    let value = "$(command 'xacro model.xacro')";

    assert_eq!(resolver.resolve_string(value, None), value);
    resolver.copy().resolve_string(value, None);

    let uses = resolver.command_uses();
    assert_eq!(uses.len(), 1);
    assert_eq!(uses.get(value).map(String::as_str), Some(value));
}
