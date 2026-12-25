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

//! Parameters and parameter files of one instance.
//!
//! The manager holds what the instance is launched with: the values and files of its own design, those the
//! parameter sets apply to it, and their substitutions resolved. Its operations are written in the modules
//! `substitution`, `parameter_paths`, `set_application` and `node_parameters`; the launcher views come from
//! `launch_parameters`.

use std::rc::Rc;
use std::sync::OnceLock;

use awsd_base::Result;
use awsd_model::model::export_schema::{LauncherParamFileData, LauncherParamValueData};
use awsd_model::model::parameters::{Parameter, ParameterFile, ParameterFileList, ParameterList};
use regex::Regex;

use super::launch_parameters::LaunchParameters;
use super::parameter_resolver::ParameterResolver;
use crate::builder::instances::instances::Instance;

/// `${input <port>}`.
pub(crate) fn input_topic_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| Regex::new(r"\$\{input[\s\x1c-\x1f]+([^}]+)\}").expect("pattern"))
}

/// `${output <port>}`.
pub(crate) fn output_topic_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| Regex::new(r"\$\{output[\s\x1c-\x1f]+([^}]+)\}").expect("pattern"))
}

/// `${parameter <name>}`.
pub(crate) fn parameter_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| Regex::new(r"\$\{parameter[\s\x1c-\x1f]+([^}]+)\}").expect("pattern"))
}

/// `${debug [output ...]}`.
pub(crate) fn debug_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| Regex::new(r"\$\{debug(?:[\s\x1c-\x1f]+([^}]*))?\}").expect("pattern"))
}

/// Parameters and parameter files of one instance.
#[derive(Default)]
pub struct ParameterManagerState {
    pub(crate) parameters: ParameterList,
    pub(crate) parameter_files: ParameterFileList,
}

/// Parameters and parameter files of one instance.
///
/// Holds what the instance is launched with: the values and files of its own design, those the parameter sets
/// apply to it, and their substitutions resolved.
#[derive(Clone, Copy)]
pub struct ParameterManager<'a> {
    pub(crate) instance: &'a Instance,
}

impl<'a> ParameterManager<'a> {
    pub(crate) fn new(instance: &'a Instance) -> ParameterManager<'a> {
        ParameterManager { instance }
    }

    /// The resolver of the instance; None for an instance that has none.
    pub fn parameter_resolver(&self) -> Option<Rc<ParameterResolver>> {
        self.instance.parameter_resolver()
    }

    /// Read the parameters without copying them.
    pub fn with_parameters<R>(&self, read: impl FnOnce(&ParameterList) -> R) -> R {
        self.instance.with(|inner| read(&inner.parameter_manager.parameters))
    }

    /// Change the parameters in place.
    pub fn with_parameters_mut<R>(&self, change: impl FnOnce(&mut ParameterList) -> R) -> R {
        self.instance
            .with_mut(|inner| change(&mut inner.parameter_manager.parameters))
    }

    /// Read the parameter files without copying them.
    pub fn with_parameter_files<R>(&self, read: impl FnOnce(&ParameterFileList) -> R) -> R {
        self.instance
            .with(|inner| read(&inner.parameter_manager.parameter_files))
    }

    /// Change the parameter files in place.
    pub fn with_parameter_files_mut<R>(&self, change: impl FnOnce(&mut ParameterFileList) -> R) -> R {
        self.instance
            .with_mut(|inner| change(&mut inner.parameter_manager.parameter_files))
    }

    /// Get all parameters.
    pub fn get_all_parameters(&self) -> Vec<Parameter> {
        self.with_parameters(|parameters| parameters.list.clone())
    }

    /// Get all parameter files.
    pub fn get_all_parameter_files(&self) -> Vec<ParameterFile> {
        self.with_parameter_files(|parameter_files| parameter_files.list.clone())
    }

    /// The parameters and files as they are now, for the launcher views.
    fn launch_view(&self) -> LaunchView<'a> {
        LaunchView {
            manager: *self,
            parameters: self.get_all_parameters(),
            parameter_files: self.get_all_parameter_files(),
            parameter_resolver: self.parameter_resolver(),
        }
    }

    /// Get all parameters for launcher generation: see `LaunchParameters::get_parameters_for_launch`.
    pub fn get_parameters_for_launch(&self) -> Vec<LauncherParamValueData> {
        self.launch_view().get_parameters_for_launch()
    }

    /// Get all parameter files for launcher generation: see `LaunchParameters::get_parameter_files_for_launch`.
    pub fn get_parameter_files_for_launch(&self) -> Result<Vec<LauncherParamFileData>> {
        self.launch_view().get_parameter_files_for_launch()
    }

    /// Get parameter files whose path keeps launch-time substitutions, in priority order: see
    /// `LaunchParameters::get_launch_time_parameter_files`.
    pub fn get_launch_time_parameter_files(&self) -> Result<Vec<LauncherParamFileData>> {
        self.launch_view().get_launch_time_parameter_files()
    }
}

/// The parameters and parameter files of an instance at one moment, as the launcher views read them.
struct LaunchView<'a> {
    manager: ParameterManager<'a>,
    parameters: Vec<Parameter>,
    parameter_files: Vec<ParameterFile>,
    parameter_resolver: Option<Rc<ParameterResolver>>,
}

impl LaunchParameters for LaunchView<'_> {
    fn parameter_list(&self) -> &[Parameter] {
        &self.parameters
    }

    fn parameter_file_list(&self) -> &[ParameterFile] {
        &self.parameter_files
    }

    fn parameter_resolver(&self) -> Option<&ParameterResolver> {
        self.parameter_resolver.as_deref()
    }

    fn get_package_name(&self) -> Option<String> {
        self.manager.get_package_name()
    }

    fn resolve_parameter_file_path(&self, path: &str, package_name: Option<&str>, is_override: bool) -> Result<String> {
        self.manager
            .resolve_parameter_file_path(path, package_name, is_override, None, None)
    }
}
