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

//! Resolution of the substitutions in the parameter values and parameter file paths of an instance.

use awsd_base::common::parameter_types::{canonical_type_name, read_untyped_text, scalar_text};
use awsd_base::{format_source, pyfmt, Logger, Map, Result, SourceLocation, Value};
use awsd_model::model::config::DEBUG_LEVELS;
use awsd_model::model::parameters::Parameter;
use regex::{Captures, Regex};

use super::debug_switch::debug_switch;
use super::parameter_manager::{
    debug_pattern, input_topic_pattern, output_topic_pattern, parameter_pattern, ParameterManager,
};

static LOGGER: Logger = Logger::new("autoware_system_designer.builder.parameters.substitution");

/// `pattern.sub(replace, text)` with a replacement that may fail.
fn sub(pattern: &Regex, text: &str, mut replace: impl FnMut(&Captures) -> Result<String>) -> Result<String> {
    let mut result = String::with_capacity(text.len());
    let mut last = 0;
    for captures in pattern.captures_iter(text) {
        let Some(whole) = captures.get(0) else {
            continue;
        };
        result.push_str(&text[last..whole.start()]);
        result.push_str(&replace(&captures)?);
        last = whole.end();
    }
    result.push_str(&text[last..]);
    Ok(result)
}

/// `text.split()`: the parts between runs of white space.
pub(crate) fn split_whitespace(text: &str) -> Vec<String> {
    text.split(pyfmt::is_space)
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect()
}

impl ParameterManager<'_> {
    /// Resolve all substitutions in a string.
    ///
    /// Handles:
    /// 1. `${input topic_name}`
    /// 2. `${output topic_name}`
    /// 3. `${debug [output ...]}`
    /// 4. `${parameter param_name}`
    /// 5. `$(var ...)`, `$(env ...)`, `$(find-pkg-share ...)` if resolver is available
    ///
    /// The elements of a list value are resolved one by one; a value that is neither a string nor a list is
    /// given back as it is.
    pub fn resolve_substitutions(&self, input_string: &Value, source: Option<&SourceLocation>) -> Result<Value> {
        self.resolve_substitutions_at(input_string, source, None)
    }

    /// `resolve_substitutions` with the debug level a `${debug ...}` resolves at; None for the one of the system.
    fn resolve_substitutions_at(
        &self,
        input_string: &Value,
        source: Option<&SourceLocation>,
        debug_level: Option<&str>,
    ) -> Result<Value> {
        match input_string {
            Value::List(elements) => Ok(Value::List(
                elements
                    .iter()
                    .map(|element| self.resolve_substitutions_at(element, source, debug_level))
                    .collect::<Result<Vec<Value>>>()?,
            )),
            Value::Str(text) if !text.is_empty() => Ok(Value::Str(self.resolve_text(text, source, debug_level)?)),
            other => Ok(other.clone()),
        }
    }

    /// The substitutions of a text that is not empty.
    fn resolve_text(&self, text: &str, source: Option<&SourceLocation>, debug_level: Option<&str>) -> Result<String> {
        // 1. Resolve ${input ...}
        let resolved_value = self.resolve_input_topic_string(text, source);

        // 2. Resolve ${output ...}
        let resolved_value = self.resolve_output_topic_string(&resolved_value, source);

        // 3. Resolve ${debug ...}
        let resolved_value = sub(debug_pattern(), &resolved_value, |captures| {
            self.resolve_debug_match(captures, source, debug_level)
        })?;

        // 4. Resolve ${parameter ...}
        let resolved_value = self.resolve_parameter_string(&resolved_value, source);

        // 5. Resolve global/env vars if resolver exists
        match self.parameter_resolver() {
            Some(resolver) => Ok(resolver.resolve_string(&resolved_value, source)),
            None => Ok(resolved_value),
        }
    }

    /// Resolve any remaining substitutions in all parameters and parameter files.
    pub fn resolve_all_parameters(&self) -> Result<()> {
        // Resolve all parameter values
        let count = self.with_parameters(|parameters| parameters.list.len());
        for index in 0..count {
            let Some(mut param) = self.with_parameters(|parameters| parameters.list.get(index).cloned()) else {
                break;
            };
            if !(param.value.is_str() || param.value.is_list()) || !param.allow_substs {
                continue;
            }
            if param.value.as_str().is_some_and(|text| debug_pattern().is_match(text)) {
                let values = self.debug_switch_values(&param)?;
                param.debug_switch = values.clone();
                self.with_parameters_mut(|parameters| {
                    if let Some(stored) = parameters.list.get_mut(index) {
                        stored.debug_switch = values;
                    }
                });
            }
            let resolved_value = self.resolved_value(&param, None)?;
            self.with_parameters_mut(|parameters| {
                let Some(stored) = parameters.list.get_mut(index) else {
                    return;
                };
                if resolved_value != stored.value {
                    let data_type = Value::from(stored.data_type.clone());
                    stored.assign(resolved_value, &data_type);
                }
            });
        }

        // Resolve all parameter file paths
        let count = self.with_parameter_files(|files| files.list.len());
        for index in 0..count {
            let Some(param_file) = self.with_parameter_files(|files| files.list.get(index).cloned()) else {
                break;
            };
            if param_file.path.is_empty() {
                continue;
            }
            let resolved_path = self.resolve_text(&param_file.path, param_file.source.as_ref(), None)?;
            if resolved_path != param_file.path {
                self.with_parameter_files_mut(|files| {
                    if let Some(stored) = files.list.get_mut(index) {
                        stored.path = resolved_path;
                    }
                });
            }
        }
        Ok(())
    }

    /// Resolve `${input port_name}` substitutions.
    fn resolve_input_topic_string(&self, input_string: &str, source: Option<&SourceLocation>) -> String {
        input_topic_pattern()
            .replace_all(input_string, |captures: &Captures| {
                self.resolve_input_topic_match(captures, source)
            })
            .into_owned()
    }

    /// Resolve a single `${input port_name}` match.
    fn resolve_input_topic_match(&self, captures: &Captures, source: Option<&SourceLocation>) -> String {
        let port_name = pyfmt::strip(&captures[1]);
        match self.instance.link_manager().in_port(port_name) {
            Some(in_port) => {
                let topic = in_port.get_topic();
                if topic.is_empty() {
                    "none".to_string()
                } else {
                    topic
                }
            }
            None => {
                LOGGER.warning(format!(
                    "Input port not found for substitution: {port_name} in {}{}",
                    self.instance.name(),
                    format_source(source)
                ));
                // Return original if not found
                captures[0].to_string()
            }
        }
    }

    /// Resolve `${output port_name}` substitutions.
    fn resolve_output_topic_string(&self, input_string: &str, source: Option<&SourceLocation>) -> String {
        output_topic_pattern()
            .replace_all(input_string, |captures: &Captures| {
                self.resolve_output_topic_match(captures, source)
            })
            .into_owned()
    }

    /// Resolve a single `${output port_name}` match.
    fn resolve_output_topic_match(&self, captures: &Captures, source: Option<&SourceLocation>) -> String {
        let port_name = pyfmt::strip(&captures[1]);
        match self.instance.link_manager().out_port(port_name) {
            Some(out_port) => {
                let topic = out_port.get_topic();
                if topic.is_empty() {
                    "none".to_string()
                } else {
                    topic
                }
            }
            None => {
                LOGGER.warning(format!(
                    "Output port not found for substitution: {port_name} in {}{}",
                    self.instance.name(),
                    format_source(source)
                ));
                // Return original if not found
                captures[0].to_string()
            }
        }
    }

    /// Resolve a single `${debug [output ...]}` match to "true" or "false".
    fn resolve_debug_match(
        &self,
        captures: &Captures,
        source: Option<&SourceLocation>,
        debug_level: Option<&str>,
    ) -> Result<String> {
        let names = split_whitespace(captures.get(1).map_or("", |group| group.as_str()));
        let value = debug_switch(self.instance, &names, source, debug_level)?;
        Ok(if value { "true" } else { "false" }.to_string())
    }

    /// Value with its substitutions resolved; a string without a type is read as launch reads it.
    fn resolved_value(&self, param: &Parameter, debug_level: Option<&str>) -> Result<Value> {
        let resolved_value = self.resolve_substitutions_at(&param.value, param.source.as_ref(), debug_level)?;
        let Value::Str(text) = &resolved_value else {
            return Ok(resolved_value);
        };
        if param.data_type.as_deref() == Some("bool") && (text == "true" || text == "false") {
            return Ok(Value::Bool(text == "true"));
        }
        if canonical_type_name(&Value::from(param.data_type.clone())).is_none() {
            return Ok(read_untyped_text(text).0);
        }
        Ok(resolved_value)
    }

    /// Value of a `${debug ...}` parameter at each debug level up to the one of the system.
    fn debug_switch_values(&self, param: &Parameter) -> Result<Value> {
        let mut values = Map::new();
        let debug_level = self.instance.debug_level();
        let Some(last) = DEBUG_LEVELS.iter().position(|level| *level == debug_level) else {
            return Err(awsd_base::Error::unexpected_class(
                "ValueError",
                "tuple.index(x): x not in tuple",
            ));
        };
        for level in &DEBUG_LEVELS[..=last] {
            values.insert(*level, self.resolved_value(param, Some(level))?);
        }
        Ok(Value::Map(values))
    }

    /// Resolve `${parameter param_name}` substitutions.
    fn resolve_parameter_string(&self, input_string: &str, source: Option<&SourceLocation>) -> String {
        parameter_pattern()
            .replace_all(input_string, |captures: &Captures| {
                self.resolve_parameter_match(captures, source)
            })
            .into_owned()
    }

    /// Resolve a single `${parameter param_name}` match.
    fn resolve_parameter_match(&self, captures: &Captures, source: Option<&SourceLocation>) -> String {
        let param_name = pyfmt::strip(&captures[1]);
        // Look up parameter in self.parameters
        // We need to get the effective value of the parameter
        let param_value = self.with_parameters(|parameters| parameters.get_parameter(param_name).cloned());

        match param_value.filter(|value| !value.is_null()) {
            Some(param_value) => scalar_text(&param_value),
            None => {
                LOGGER.warning(format!(
                    "Parameter not found for substitution: {param_name} in {}{}",
                    self.instance.name(),
                    format_source(source)
                ));
                // Return original if not found
                captures[0].to_string()
            }
        }
    }
}
