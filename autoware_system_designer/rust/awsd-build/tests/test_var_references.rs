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

//! References to variables, arguments and the environment in a resolved string.

mod common;

use awsd_base::log::capture;
use awsd_base::{vlist, vmap};
use awsd_build::builder::parameters::parameter_resolver::ParameterResolver;
use indexmap::IndexMap;

use common::warnings;

fn resolver() -> ParameterResolver {
    let resolver = ParameterResolver::new(
        &vlist![vmap! {"name" => "vehicle_model", "value" => "car"}],
        &IndexMap::new(),
    )
    .expect("resolver");
    resolver.declare_arguments(&["individual_params_path"]);
    resolver
}

#[test]
fn test_variable_resolves_at_build_time() {
    assert_eq!(
        resolver().resolve_string("$(var vehicle_model)_description", None),
        "car_description"
    );
}

#[test]
fn test_argument_stays_for_launch_time_without_warning() {
    let resolver = resolver();
    let (result, records) =
        capture(|| resolver.resolve_string("$(var individual_params_path)/robot_description.param.yaml", None));
    assert_eq!(result, "$(var individual_params_path)/robot_description.param.yaml");
    assert!(resolver.undefined_variables().is_empty());
    assert!(warnings(&records).is_empty());
}

#[test]
fn test_undeclared_name_is_recorded_and_warned_once() {
    let resolver = resolver();
    let ((), records) = capture(|| {
        resolver.resolve_string("$(var vehical_model)", None);
        resolver.resolve_string("$(var vehical_model)", None);
    });
    assert_eq!(
        resolver.undefined_variables().keys().collect::<Vec<_>>(),
        ["vehical_model"]
    );
    let warnings = warnings(&records);
    assert_eq!(warnings.len(), 1);
    assert_eq!(
        warnings[0],
        "Undefined variable: $(var vehical_model) is neither a system variable nor a system argument"
    );
}

#[test]
fn test_copies_share_arguments_and_undefined_record() {
    let resolver = resolver();
    let child = resolver.copy();
    let ((), _) = capture(|| {
        assert_eq!(
            child.resolve_string("$(var individual_params_path)", None),
            "$(var individual_params_path)"
        );
        child.resolve_string("$(var unknown)", None);
    });
    assert!(resolver.undefined_variables().contains_key("unknown"));
}

#[test]
fn test_name_with_punctuation_or_padding_resolves() {
    let resolver = ParameterResolver::new(
        &vlist![
            vmap! {"name" => "front-lidar", "value" => "a"},
            vmap! {"name" => "group/enable", "value" => "b"}
        ],
        &IndexMap::new(),
    )
    .expect("resolver");
    assert_eq!(
        resolver.resolve_string("$(var front-lidar)$(var  group/enable )", None),
        "ab"
    );
}

#[test]
fn test_unresolved_name_with_punctuation_is_warned() {
    let resolver = resolver();
    let (result, records) = capture(|| resolver.resolve_string("$(var rear-lidar)", None));
    assert_eq!(result, "$(var rear-lidar)");
    assert_eq!(
        resolver.undefined_variables().keys().collect::<Vec<_>>(),
        ["rear-lidar"]
    );
    assert_eq!(warnings(&records).len(), 1);
}

#[test]
fn test_env_value_is_read_by_name_when_a_default_follows() {
    std::env::set_var("ASD_TEST_SET", "from_env");
    let resolver = resolver();
    assert_eq!(resolver.resolve_string("$(env ASD_TEST_SET)", None), "from_env");
    assert_eq!(
        resolver.resolve_string("$(env ASD_TEST_SET fallback)/x", None),
        "from_env/x"
    );
    assert_eq!(
        resolver.resolve_string("$(env ASD_TEST_SET 'two words')", None),
        "from_env"
    );
}

#[test]
fn test_unset_env_with_default_stays_for_launch_without_warning() {
    std::env::remove_var("ASD_TEST_UNSET_DEFAULT");
    let resolver = resolver();
    let ((), records) = capture(|| {
        assert_eq!(
            resolver.resolve_string("$(env ASD_TEST_UNSET_DEFAULT fallback)/x", None),
            "$(env ASD_TEST_UNSET_DEFAULT fallback)/x"
        );
        assert_eq!(
            resolver.resolve_string("$(env ASD_TEST_UNSET_DEFAULT $(var vehicle_model))", None),
            "$(env ASD_TEST_UNSET_DEFAULT car)"
        );
    });
    assert!(warnings(&records).is_empty());
}

#[test]
fn test_unset_env_without_default_stays_and_warns() {
    std::env::remove_var("ASD_TEST_UNSET");
    let resolver = resolver();
    let (result, records) = capture(|| resolver.resolve_string("$(env ASD_TEST_UNSET)", None));
    assert_eq!(result, "$(env ASD_TEST_UNSET)");
    assert_eq!(
        warnings(&records),
        ["Environment variable not set: $(env ASD_TEST_UNSET)"]
    );
}
