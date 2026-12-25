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

//! Environment variable parsing shared across the builder.

/// Boolean environment variable; any value outside 1/true/on/yes/y (in any case) is false.
pub fn env_flag(name: &str, default: bool) -> bool {
    match std::env::var_os(name) {
        // A value that is no Unicode text is none of the accepted ones.
        Some(value) => value.to_str().is_some_and(truthy),
        None => default,
    }
}

/// True for 1/true/on/yes/y in any case, surrounding whitespace apart.
pub fn truthy(value: &str) -> bool {
    matches!(
        crate::pyfmt::strip(value).to_lowercase().as_str(),
        "1" | "true" | "on" | "yes" | "y"
    )
}

/// Value of an environment variable, or the default when it is unset.
pub fn env_or(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_string())
}
