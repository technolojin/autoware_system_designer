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

//! Rules of a system the schema cannot state, checked where a mode is applied.

use awsd_base::{vlist, vmap, ErrorKind, Value};
use awsd_build::builder::modes::apply_mode_configuration;
use awsd_model::model::config::{ConfigCommon, SystemConfig};

#[test]
fn test_mode_does_not_change_arguments() {
    for section in ["override", "remove"] {
        let arguments = vlist![vmap! {"name" => "vehicle_id"}];
        let config = SystemConfig {
            common: ConfigCommon {
                name: "A".to_string(),
                full_name: "A.system".to_string(),
                entity_type: "system".to_string(),
                config: Value::Map(Default::default()),
                ..Default::default()
            },
            arguments: arguments.clone(),
            modes: vlist![vmap! {"name" => "Sim"}],
            mode_configs: vmap! {"Sim" => vmap! {section => vmap! {"arguments" => arguments}}},
            ..Default::default()
        };
        let error = apply_mode_configuration(&config, &Value::from("Sim")).expect_err("a mode changing arguments");
        assert_eq!(error.kind, ErrorKind::Validation, "{section}");
        assert!(error.to_string().contains("same in every mode"), "{section}: {error}");
    }
}
