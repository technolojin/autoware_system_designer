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

//! Errors of the system designer.
//!
//! A failure is stated once: the site that raises owns the message, the layers around it attach context frames
//! instead of wrapping it again, and the process boundary renders message, frames and hints as one block.

use std::fmt;

use crate::source::{format_source, SourceLocation};

/// What kind of failure an error states.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    SystemDesigner,
    NodeConfiguration,
    ModuleConfiguration,
    ParameterConfiguration,
    Deployment,
    Validation,
    /// A design file declares a format version this tool cannot read; also a validation error.
    FormatVersion,
    /// A failure no design states, such as a file that cannot be written; the boundary reports it as unexpected.
    Unexpected,
}

/// One layer of work the error passed through on its way out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextFrame {
    pub activity: String,
    pub source: Option<SourceLocation>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    pub kind: ErrorKind,
    pub message: String,
    pub source: Option<SourceLocation>,
    pub context: Vec<ContextFrame>,
    pub hints: Vec<String>,
    /// Name of the builtin exception class an unexpected failure stands for (`TypeError`, `KeyError`); None for
    /// a designer error and for a failure whose class is not known.
    pub class: Option<&'static str>,
}

/// Errors are boxed: a result stays one word wide on the path that succeeds.
pub type Result<T> = std::result::Result<T, Box<Error>>;

impl Error {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Box<Error> {
        Box::new(Error {
            kind,
            message: message.into(),
            source: None,
            context: Vec::new(),
            hints: Vec::new(),
            class: None,
        })
    }

    pub fn validation(message: impl Into<String>) -> Box<Error> {
        Error::new(ErrorKind::Validation, message)
    }

    pub fn deployment(message: impl Into<String>) -> Box<Error> {
        Error::new(ErrorKind::Deployment, message)
    }

    pub fn format_version(message: impl Into<String>) -> Box<Error> {
        Error::new(ErrorKind::FormatVersion, message)
    }

    pub fn node_configuration(message: impl Into<String>) -> Box<Error> {
        Error::new(ErrorKind::NodeConfiguration, message)
    }

    pub fn module_configuration(message: impl Into<String>) -> Box<Error> {
        Error::new(ErrorKind::ModuleConfiguration, message)
    }

    pub fn parameter_configuration(message: impl Into<String>) -> Box<Error> {
        Error::new(ErrorKind::ParameterConfiguration, message)
    }

    pub fn unexpected(message: impl Into<String>) -> Box<Error> {
        Error::new(ErrorKind::Unexpected, message)
    }

    /// An unexpected failure standing for a builtin exception of the class `class`.
    pub fn unexpected_class(class: &'static str, message: impl Into<String>) -> Box<Error> {
        let mut error = Error::new(ErrorKind::Unexpected, message);
        error.class = Some(class);
        error
    }

    /// Name of the exception class the error stands for: the class of its kind, or the builtin class of an
    /// unexpected failure (`Exception` when that is not known).
    pub fn class_name(&self) -> &'static str {
        match self.kind {
            ErrorKind::SystemDesigner => "SystemDesignerError",
            ErrorKind::NodeConfiguration => "NodeConfigurationError",
            ErrorKind::ModuleConfiguration => "ModuleConfigurationError",
            ErrorKind::ParameterConfiguration => "ParameterConfigurationError",
            ErrorKind::Deployment => "DeploymentError",
            ErrorKind::Validation => "ValidationError",
            ErrorKind::FormatVersion => "FormatVersionError",
            ErrorKind::Unexpected => self.class.unwrap_or("Exception"),
        }
    }

    pub fn with_source(mut self: Box<Self>, source: SourceLocation) -> Box<Error> {
        self.source = Some(source);
        self
    }

    pub fn add_context(mut self: Box<Self>, activity: impl Into<String>, source: Option<SourceLocation>) -> Box<Error> {
        self.context.push(ContextFrame {
            activity: activity.into(),
            source,
        });
        self
    }

    pub fn add_hint(&mut self, hint: impl Into<String>) {
        let hint = hint.into();
        if !hint.is_empty() && !self.hints.contains(&hint) {
            self.hints.push(hint);
        }
    }

    /// True for an error a design states; false for an unexpected failure.
    pub fn is_designer_error(&self) -> bool {
        self.kind != ErrorKind::Unexpected
    }

    pub fn is_validation(&self) -> bool {
        matches!(self.kind, ErrorKind::Validation | ErrorKind::FormatVersion)
    }

    /// A designer error gains a context frame; an unexpected one becomes an error of `wrap` with the frame.
    pub fn annotate(
        mut self: Box<Self>,
        activity: impl Into<String>,
        source: Option<SourceLocation>,
        wrap: ErrorKind,
    ) -> Box<Error> {
        if !self.is_designer_error() {
            self.kind = wrap;
            self.source = source.clone();
        }
        self.add_context(activity, source)
    }

    /// One block: message and source, context from the innermost frame out, hints.
    pub fn render(&self) -> String {
        let mut lines = vec![format!("{}{}", self.message, format_source(self.source.as_ref()))];
        if !self.context.is_empty() {
            lines.push("while:".to_string());
            for frame in &self.context {
                lines.push(format!(
                    "  - {}{}",
                    frame.activity,
                    format_source(frame.source.as_ref())
                ));
            }
        }
        lines.extend(self.hints.iter().cloned());
        lines.join("\n")
    }
}

impl fmt::Display for Error {
    /// The message alone, as `str(exc)` gives it.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Box<Error> {
    fn from(error: std::io::Error) -> Self {
        Error::unexpected(error.to_string())
    }
}

/// Attach one context frame to an error leaving a block of work.
pub trait ErrorContext<T> {
    fn context(self, activity: impl FnOnce() -> String, source: Option<&SourceLocation>) -> Result<T>;
    fn context_as(
        self,
        activity: impl FnOnce() -> String,
        source: Option<&SourceLocation>,
        wrap: ErrorKind,
    ) -> Result<T>;
}

impl<T> ErrorContext<T> for Result<T> {
    fn context(self, activity: impl FnOnce() -> String, source: Option<&SourceLocation>) -> Result<T> {
        self.context_as(activity, source, ErrorKind::Validation)
    }

    fn context_as(
        self,
        activity: impl FnOnce() -> String,
        source: Option<&SourceLocation>,
        wrap: ErrorKind,
    ) -> Result<T> {
        self.map_err(|error| error.annotate(activity(), source.cloned(), wrap))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_states_the_failure_once() {
        let failed: Result<()> = Err(Error::validation("port 'a' not found"));
        let mut error = failed
            .context(|| "building module 'm'".to_string(), None)
            .context(|| "building mode 'default'".to_string(), None)
            .unwrap_err();
        error.add_hint("Note: check the port name");
        error.add_hint("Note: check the port name");
        assert_eq!(
            error.render(),
            "port 'a' not found\nwhile:\n  - building module 'm'\n  - building mode 'default'\nNote: check the port name"
        );
    }

    #[test]
    fn unexpected_error_is_wrapped_once() {
        let failed: Result<()> = Err(Error::unexpected("disk full"));
        let error = failed
            .context_as(|| "writing".to_string(), None, ErrorKind::Deployment)
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Deployment);
        assert_eq!(error.context.len(), 1);
    }
}
