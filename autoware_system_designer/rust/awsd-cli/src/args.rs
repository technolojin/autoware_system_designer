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

//! Command line arguments: positionals, `--option value`, `--option=value` and `--flag`.

use std::collections::HashMap;

/// What a command accepts.
#[derive(Clone, Debug, Default)]
pub struct Spec {
    pub command: &'static str,
    pub about: &'static str,
    /// Positional arguments in order: name, help, required.
    pub positionals: Vec<(&'static str, &'static str, bool)>,
    /// Name of a positional that takes every remaining argument; it comes after the others.
    pub rest: Option<(&'static str, &'static str)>,
    /// Options taking a value: `--name`, help, default.
    pub options: Vec<(&'static str, &'static str, Option<&'static str>)>,
    /// Options taking no value: `--name`, help.
    pub flags: Vec<(&'static str, &'static str)>,
}

/// Arguments of one command as parsed against its spec.
#[derive(Clone, Debug, Default)]
pub struct Args {
    positionals: HashMap<&'static str, String>,
    rest: Vec<String>,
    options: HashMap<&'static str, String>,
    flags: Vec<&'static str>,
    lists: HashMap<&'static str, Vec<String>>,
}

/// Why parsing stopped.
#[derive(Debug, PartialEq, Eq)]
pub enum Stop {
    /// `--help`: the text to print, with exit code 0.
    Help(String),
    /// A usage error: the text to print, with exit code 2.
    Usage(String),
}

impl Spec {
    pub fn usage(&self) -> String {
        let mut line = format!("usage: awsd {}", self.command);
        for (name, _, _) in &self.options {
            line.push_str(&format!(" [{name} VALUE]"));
        }
        for (name, _) in &self.flags {
            line.push_str(&format!(" [{name}]"));
        }
        for (name, _, required) in &self.positionals {
            line.push_str(&if *required {
                format!(" <{name}>")
            } else {
                format!(" [{name}]")
            });
        }
        if let Some((name, _)) = self.rest {
            line.push_str(&format!(" [{name}...]"));
        }
        line
    }

    pub fn help(&self) -> String {
        let mut lines = vec![self.usage(), String::new(), self.about.to_string()];
        if !self.positionals.is_empty() || self.rest.is_some() {
            lines.push(String::new());
            lines.push("arguments:".to_string());
            for (name, help, _) in &self.positionals {
                lines.push(format!("  {name:<24} {help}"));
            }
            if let Some((name, help)) = self.rest {
                lines.push(format!("  {name:<24} {help}"));
            }
        }
        if !self.options.is_empty() || !self.flags.is_empty() {
            lines.push(String::new());
            lines.push("options:".to_string());
            for (name, help, default) in &self.options {
                let default = default.map(|d| format!(" (default: {d})")).unwrap_or_default();
                lines.push(format!("  {:<24} {help}{default}", format!("{name} VALUE")));
            }
            for (name, help) in &self.flags {
                lines.push(format!("  {name:<24} {help}"));
            }
        }
        lines.join("\n")
    }

    /// A usage error of the command, for what a command checks itself after parsing.
    pub fn usage_error(&self, message: String) -> Stop {
        Stop::Usage(format!("{}\nawsd {}: error: {message}", self.usage(), self.command))
    }

    /// Parse the arguments that follow the command name.
    pub fn parse(&self, arguments: &[String]) -> Result<Args, Stop> {
        self.parse_lists(arguments, &[])
    }

    /// Parse the arguments that follow the command name, where each option named in `lists` takes one or more
    /// values: every argument up to the next one that looks like an option, as `nargs="+"` of `argparse`.
    pub fn parse_lists(&self, arguments: &[String], lists: &[&str]) -> Result<Args, Stop> {
        let mut args = Args::default();
        for (name, _, default) in &self.options {
            if let Some(default) = default {
                args.options.insert(name, (*default).to_string());
            }
        }
        let mut position = 0;
        let mut only_positionals = false;
        let mut iter = arguments.iter();
        while let Some(argument) = iter.next() {
            if !only_positionals && argument == "--" {
                only_positionals = true;
                continue;
            }
            if !only_positionals && (argument == "--help" || argument == "-h") {
                return Err(Stop::Help(self.help()));
            }
            if !only_positionals && argument.starts_with("--") {
                let (name, inline) = match argument.split_once('=') {
                    Some((name, value)) => (name, Some(value.to_string())),
                    None => (argument.as_str(), None),
                };
                if let Some((flag, _)) = self.flags.iter().find(|(flag, _)| *flag == name) {
                    if inline.is_some() {
                        return Err(self.usage_error(format!("argument {name}: takes no value")));
                    }
                    args.flags.push(flag);
                    continue;
                }
                let Some((option, _, _)) = self.options.iter().find(|(option, _, _)| *option == name) else {
                    return Err(self.usage_error(format!("unrecognized arguments: {argument}")));
                };
                if lists.contains(option) {
                    let mut values: Vec<String> = inline.into_iter().collect();
                    if values.is_empty() {
                        while let Some(value) = iter.clone().next().filter(|value| !looks_like_option(value)) {
                            values.push(value.clone());
                            iter.next();
                        }
                    }
                    if values.is_empty() {
                        return Err(self.usage_error(format!("argument {name}: expected at least one argument")));
                    }
                    args.lists.insert(option, values);
                    continue;
                }
                let value = match inline {
                    Some(value) => value,
                    None => match iter.next() {
                        Some(value) => value.clone(),
                        None => return Err(self.usage_error(format!("argument {name}: expected one argument"))),
                    },
                };
                args.options.insert(option, value);
                continue;
            }
            match self.positionals.get(position) {
                Some((name, _, _)) => {
                    args.positionals.insert(name, argument.clone());
                    position += 1;
                }
                None if self.rest.is_some() => args.rest.push(argument.clone()),
                None => return Err(self.usage_error(format!("unrecognized arguments: {argument}"))),
            }
        }
        let missing: Vec<&str> = self
            .positionals
            .iter()
            .skip(position)
            .filter(|(_, _, required)| *required)
            .map(|(n, _, _)| *n)
            .collect();
        if !missing.is_empty() {
            return Err(self.usage_error(format!("the following arguments are required: {}", missing.join(", "))));
        }
        Ok(args)
    }
}

impl Args {
    /// Value of a required positional.
    pub fn positional(&self, name: &str) -> &str {
        self.positionals.get(name).map(String::as_str).unwrap_or_default()
    }

    pub fn optional_positional(&self, name: &str) -> Option<&str> {
        self.positionals.get(name).map(String::as_str)
    }

    pub fn rest(&self) -> &[String] {
        &self.rest
    }

    pub fn option(&self, name: &str) -> Option<&str> {
        self.options.get(name).map(String::as_str)
    }

    pub fn flag(&self, name: &str) -> bool {
        self.flags.contains(&name)
    }

    /// Values of an option that takes one or more; None when the option is not given.
    pub fn list(&self, name: &str) -> Option<&[String]> {
        self.lists.get(name).map(Vec::as_slice)
    }
}

/// True for an argument `argparse` reads as an option and not as a value: it starts with `-`, and is neither
/// `-` alone, nor a negative number, nor a text with a space.
fn looks_like_option(argument: &str) -> bool {
    let Some(rest) = argument.strip_prefix('-') else {
        return false;
    };
    if rest.is_empty() || argument.contains(' ') {
        return false;
    }
    // A negative number: `-<digits>` or `-<digits>.<digits>` with digits after the point.
    let (whole, fraction) = rest.split_once('.').unwrap_or((rest, ""));
    let digits = |text: &str| text.chars().all(|c| c.is_ascii_digit());
    let negative_number = if rest.contains('.') {
        digits(whole) && !fraction.is_empty() && digits(fraction)
    } else {
        digits(whole)
    };
    !negative_number
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> Spec {
        Spec {
            command: "deploy",
            about: "Build a deployment.",
            positionals: vec![
                ("target", "what to build", true),
                ("workspace_yaml", "optional file", false),
            ],
            rest: None,
            options: vec![("--package", "owner", None), ("--strict", "policy", Some("auto"))],
            flags: vec![("--unit-packages-only", "stop early")],
        }
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn options_and_positionals_in_any_order() {
        let args = spec()
            .parse(&strings(&[
                "--package",
                "pkg",
                "a.system",
                "--unit-packages-only",
                "ws.yaml",
            ]))
            .unwrap();
        assert_eq!(args.positional("target"), "a.system");
        assert_eq!(args.optional_positional("workspace_yaml"), Some("ws.yaml"));
        assert_eq!(args.option("--package"), Some("pkg"));
        assert_eq!(args.option("--strict"), Some("auto"));
        assert!(args.flag("--unit-packages-only"));
        let args = spec().parse(&strings(&["--strict=on", "a.system"])).unwrap();
        assert_eq!(args.option("--strict"), Some("on"));
        assert_eq!(args.optional_positional("workspace_yaml"), None);
    }

    #[test]
    fn usage_errors() {
        assert!(matches!(spec().parse(&strings(&[])), Err(Stop::Usage(text)) if text.contains("required: target")));
        assert!(matches!(spec().parse(&strings(&["a", "--nope"])), Err(Stop::Usage(_))));
        assert!(matches!(spec().parse(&strings(&["a", "b", "c"])), Err(Stop::Usage(_))));
        assert!(matches!(spec().parse(&strings(&["--help"])), Err(Stop::Help(_))));
    }

    #[test]
    fn option_with_several_values() {
        let lists = ["--package"];
        let args = spec().parse_lists(
            &strings(&["a.system", "--package", "x", "-1", "-", "--strict", "on"]),
            &lists,
        );
        let args = args.unwrap();
        assert_eq!(args.list("--package"), Some(strings(&["x", "-1", "-"]).as_slice()));
        assert_eq!(args.option("--package"), None);
        assert_eq!(args.option("--strict"), Some("on"));
        assert_eq!(args.positional("target"), "a.system");
        // The values go on to the next option, so a positional after them is one of them.
        let args = spec().parse_lists(&strings(&["--package", "x", "y"]), &lists);
        assert!(matches!(args, Err(Stop::Usage(text)) if text.contains("required: target")));
        // A value given with `=` is the only one, and the last occurrence of the option counts.
        let args = spec()
            .parse_lists(&strings(&["--package=x", "t", "--package", "y", "z"]), &lists)
            .unwrap();
        assert_eq!(args.list("--package"), Some(strings(&["y", "z"]).as_slice()));
        assert_eq!(args.positional("target"), "t");
        let args = spec().parse_lists(&strings(&["t", "--package", "--strict", "on"]), &lists);
        assert!(matches!(args, Err(Stop::Usage(text)) if text.contains("--package: expected at least one argument")));
        assert_eq!(spec().parse(&strings(&["t"])).unwrap().list("--package"), None);
    }
}
