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

//! Boolean environment variables.

use std::sync::{Mutex, MutexGuard};

use awsd_base::env::env_flag;

const VAR: &str = "AUTOWARE_SYSTEM_DESIGNER_TEST_FLAG";

/// Held by every test: they set the same variable.
static ENVIRONMENT: Mutex<()> = Mutex::new(());

fn environment() -> MutexGuard<'static, ()> {
    ENVIRONMENT.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[test]
fn test_truthy_values() {
    let _environment = environment();
    for value in ["1", "true", "TRUE", "on", "yes", "y", " Yes "] {
        std::env::set_var(VAR, value);
        assert!(env_flag(VAR, false), "{value:?}");
    }
    std::env::remove_var(VAR);
}

#[test]
fn test_falsy_values() {
    let _environment = environment();
    for value in ["0", "off", "false", "no", "", "enable"] {
        std::env::set_var(VAR, value);
        assert!(!env_flag(VAR, true), "{value:?}");
    }
    std::env::remove_var(VAR);
}

#[test]
fn test_unset_returns_default() {
    let _environment = environment();
    std::env::remove_var(VAR);
    assert!(env_flag(VAR, true));
    assert!(!env_flag(VAR, false));
}

#[test]
fn a_value_that_is_no_text_is_false() {
    use std::os::unix::ffi::OsStrExt;
    let _environment = environment();
    std::env::set_var(VAR, std::ffi::OsStr::from_bytes(b"yes\xff"));
    assert!(!env_flag(VAR, true));
    std::env::set_var(VAR, "\u{1f}Y\u{3000}");
    assert!(env_flag(VAR, false));
    std::env::remove_var(VAR);
}
