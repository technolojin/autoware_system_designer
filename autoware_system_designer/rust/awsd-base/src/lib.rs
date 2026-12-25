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

//! Base of the Autoware System Designer builder: values of design files and the text forms the Python builder
//! this workspace replaces gave them.

pub mod common;
pub mod env;
pub mod error;
pub mod json;
pub mod log;
pub mod ospath;
pub mod paths;
pub mod pyfmt;
pub mod source;
pub mod value;
pub mod yaml;

pub use error::{Error, ErrorContext, ErrorKind, Result};
pub use log::Logger;
pub use source::{format_source, Mark, SourceLocation, SourceMap};
pub use value::{Map, Value};
