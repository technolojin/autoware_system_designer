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

//! Command line arguments as Python's `argparse` reads them, for a command that keeps the command line of the
//! Python script it replaces: options by an unambiguous prefix, `--option=value`, `--`, positionals that end at
//! the first option after them, and the usage errors with their texts.

use std::collections::{BTreeMap, HashMap};

use awsd_base::pyfmt;

use crate::args::Stop;

/// How many command line arguments an argument takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Nargs {
    /// None: `-h`.
    Zero,
    /// Exactly one, the `nargs=None` of `argparse`.
    One,
    /// `nargs="?"`.
    Optional,
    /// `nargs="*"`.
    ZeroOrMore,
}

/// What an argument does with its values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Store,
    Help,
}

/// One argument of a parser: an option when it has option strings, else a positional.
#[derive(Clone, Debug)]
pub struct Argument {
    dest: &'static str,
    option_strings: Vec<&'static str>,
    nargs: Nargs,
    choices: Option<&'static [&'static str]>,
    default: Option<&'static str>,
    kind: Kind,
}

impl Argument {
    /// An option taking values: `--name`.
    pub fn option(option_string: &'static str, nargs: Nargs) -> Self {
        Argument {
            dest: option_string.trim_start_matches('-'),
            option_strings: vec![option_string],
            nargs,
            choices: None,
            default: None,
            kind: Kind::Store,
        }
    }

    /// A positional argument.
    pub fn positional(dest: &'static str, nargs: Nargs) -> Self {
        Argument {
            dest,
            option_strings: Vec::new(),
            nargs,
            choices: None,
            default: None,
            kind: Kind::Store,
        }
    }

    /// The values the argument accepts.
    pub fn choices(mut self, choices: &'static [&'static str]) -> Self {
        self.choices = Some(choices);
        self
    }

    /// The value of the argument when the command line does not give it.
    pub fn default(mut self, default: &'static str) -> Self {
        self.default = Some(default);
        self
    }

    /// Name of the argument in an error.
    fn name(&self) -> String {
        if self.option_strings.is_empty() {
            self.dest.to_string()
        } else {
            self.option_strings.join("/")
        }
    }

    fn is_option(&self) -> bool {
        !self.option_strings.is_empty()
    }
}

/// The arguments of a command and the texts `argparse` prints for them.
#[derive(Clone, Debug)]
pub struct ArgumentParser {
    prog: &'static str,
    /// The usage lines an error starts with, without a final line feed.
    usage: &'static str,
    /// What `--help` prints, without a final line feed.
    help: &'static str,
    actions: Vec<Argument>,
}

/// Values of the arguments of a command line by the name of each argument.
#[derive(Clone, Debug, Default)]
pub struct Namespace {
    values: HashMap<&'static str, Vec<String>>,
}

impl Namespace {
    /// Value of an argument that takes one; None for one that has neither a value nor a default.
    pub fn value(&self, dest: &str) -> Option<&str> {
        self.values
            .get(dest)
            .and_then(|values| values.first())
            .map(String::as_str)
    }

    /// Values of an argument that takes several; None when it is not given and has no default.
    pub fn values(&self, dest: &str) -> Option<&[String]> {
        self.values.get(dest).map(Vec::as_slice)
    }
}

/// An option found in a command line argument: the argument of the parser (None for an unknown option), the
/// option string, the separator of a value in the same argument (`=`, or nothing after a short option) and that
/// value.
#[derive(Clone, Debug)]
struct OptionTuple {
    action: Option<usize>,
    option_string: String,
    sep: Option<&'static str>,
    explicit_arg: Option<String>,
}

/// True for a text that reads as a negative number: `-<digits>` or `-<digits>.<digits>`.
fn is_negative_number(text: &str) -> bool {
    let text = text.strip_suffix('\n').unwrap_or(text);
    let Some(number) = text.strip_prefix('-') else {
        return false;
    };
    let digits = |part: &str| part.chars().all(|c| pyfmt::decimal_digit(c).is_some());
    match number.split_once('.') {
        None => !number.is_empty() && digits(number),
        Some((whole, fraction)) => digits(whole) && !fraction.is_empty() && digits(fraction),
    }
}

/// True for a run of the pattern of a command line (`A` an argument, `-` the `--`) the positional takes whole.
fn positional_takes(nargs: Nargs, run: &[u8]) -> bool {
    let after_dashes = |run: &[u8]| run.iter().position(|c| *c != b'-').map_or(run.len(), |start| start);
    let rest = &run[after_dashes(run)..];
    match nargs {
        Nargs::Zero => rest.is_empty(),
        Nargs::One => rest.first() == Some(&b'A') && rest[1..].iter().all(|c| *c == b'-'),
        Nargs::Optional => {
            let rest = rest.strip_prefix(b"A").unwrap_or(rest);
            rest.iter().all(|c| *c == b'-')
        }
        Nargs::ZeroOrMore => run.iter().all(|c| *c == b'A' || *c == b'-'),
    }
}

/// Number of arguments each positional takes from the start of a pattern, each as many as it can while those
/// after it still find theirs; None when they do not all find theirs.
fn match_positionals(nargs: &[Nargs], pattern: &[u8]) -> Option<Vec<usize>> {
    let Some((first, others)) = nargs.split_first() else {
        return Some(Vec::new());
    };
    for count in (0..=pattern.len()).rev() {
        if positional_takes(*first, &pattern[..count]) {
            if let Some(mut counts) = match_positionals(others, &pattern[count..]) {
                counts.insert(0, count);
                return Some(counts);
            }
        }
    }
    None
}

/// State of one parse: what is left to read and what was read.
struct Parse<'a> {
    parser: &'a ArgumentParser,
    arg_strings: &'a [String],
    arg_strings_pattern: Vec<u8>,
    option_string_indices: BTreeMap<usize, OptionTuple>,
    /// Positionals left to be parsed, by index in the parser.
    positionals: Vec<usize>,
    extras: Vec<String>,
    namespace: Namespace,
}

impl ArgumentParser {
    /// A parser with the `-h`/`--help` option and the given arguments.
    pub fn new(prog: &'static str, usage: &'static str, help: &'static str, arguments: Vec<Argument>) -> Self {
        let mut actions = vec![Argument {
            dest: "help",
            option_strings: vec!["-h", "--help"],
            nargs: Nargs::Zero,
            choices: None,
            default: None,
            kind: Kind::Help,
        }];
        actions.extend(arguments);
        ArgumentParser {
            prog,
            usage,
            help,
            actions,
        }
    }

    /// A usage error: the usage and the message, as the parser prints them before it ends with code 2.
    pub fn error(&self, message: impl AsRef<str>) -> Stop {
        Stop::Usage(format!("{}\n{}: error: {}", self.usage, self.prog, message.as_ref()))
    }

    fn argument_error(&self, action: usize, message: impl AsRef<str>) -> Stop {
        self.error(format!(
            "argument {}: {}",
            self.actions[action].name(),
            message.as_ref()
        ))
    }

    /// Option strings of the parser with the index of their argument, in the order they were added.
    fn option_string_actions(&self) -> impl Iterator<Item = (&'static str, usize)> + '_ {
        self.actions
            .iter()
            .enumerate()
            .flat_map(|(index, action)| action.option_strings.iter().map(move |option| (*option, index)))
    }

    fn option_action(&self, option_string: &str) -> Option<usize> {
        self.option_string_actions()
            .find(|(option, _)| *option == option_string)
            .map(|(_, index)| index)
    }

    /// The options an argument of the command line may stand for: those it is a prefix of, or the short option
    /// it starts with.
    fn get_option_tuples(&self, option_string: &str) -> Vec<OptionTuple> {
        let mut result = Vec::new();
        let mut characters = option_string.chars();
        let second = characters.nth(1);
        if second == Some('-') {
            // Option strings starting with two prefix characters are only split at the '='
            let (option_prefix, sep, explicit_arg) = match option_string.split_once('=') {
                Some((prefix, explicit_arg)) => (prefix, Some("="), Some(explicit_arg.to_string())),
                None => (option_string, None, None),
            };
            for (option, action) in self.option_string_actions() {
                if option.starts_with(option_prefix) {
                    result.push(OptionTuple {
                        action: Some(action),
                        option_string: option.to_string(),
                        sep,
                        explicit_arg: explicit_arg.clone(),
                    });
                }
            }
        } else {
            // Single character options can be concatenated with their arguments but multiple character options
            // always have to have their argument separate
            let split = option_string
                .char_indices()
                .nth(2)
                .map_or(option_string.len(), |(at, _)| at);
            let (short_option_prefix, short_explicit_arg) = option_string.split_at(split);
            for (option, action) in self.option_string_actions() {
                if option == short_option_prefix {
                    result.push(OptionTuple {
                        action: Some(action),
                        option_string: option.to_string(),
                        sep: Some(""),
                        explicit_arg: Some(short_explicit_arg.to_string()),
                    });
                } else if option.starts_with(option_string) {
                    result.push(OptionTuple {
                        action: Some(action),
                        option_string: option.to_string(),
                        sep: None,
                        explicit_arg: None,
                    });
                }
            }
        }
        result
    }

    /// The option an argument of the command line is, or None for one that is a positional.
    fn parse_optional(&self, arg_string: &str) -> Result<Option<OptionTuple>, Stop> {
        // If it doesn't start with a prefix, it was meant to be positional
        if !arg_string.starts_with('-') {
            return Ok(None);
        }

        // If the option string is present in the parser, return the action
        if let Some(action) = self.option_action(arg_string) {
            return Ok(Some(OptionTuple {
                action: Some(action),
                option_string: arg_string.to_string(),
                sep: None,
                explicit_arg: None,
            }));
        }

        // If it's just a single character, it was meant to be positional
        if arg_string.chars().count() == 1 {
            return Ok(None);
        }

        // If the option string before the "=" is present, return the action
        if let Some((option_string, explicit_arg)) = arg_string.split_once('=') {
            if let Some(action) = self.option_action(option_string) {
                return Ok(Some(OptionTuple {
                    action: Some(action),
                    option_string: option_string.to_string(),
                    sep: Some("="),
                    explicit_arg: Some(explicit_arg.to_string()),
                }));
            }
        }

        // Search through all possible prefixes of the option string and all actions in the parser for possible
        // interpretations
        let mut option_tuples = self.get_option_tuples(arg_string);

        // If multiple actions match, the option string was ambiguous
        if option_tuples.len() > 1 {
            let options: Vec<&str> = option_tuples.iter().map(|tuple| tuple.option_string.as_str()).collect();
            return Err(self.error(format!(
                "ambiguous option: {arg_string} could match {}",
                options.join(", ")
            )));
        }

        // If exactly one action matched, this segmentation is good, so return the parsed action
        if let Some(option_tuple) = option_tuples.pop() {
            return Ok(Some(option_tuple));
        }

        // If it was not found as an option, but it looks like a negative number, or it contains a space, it was
        // meant to be positional
        if is_negative_number(arg_string) || arg_string.contains(' ') {
            return Ok(None);
        }

        // It was meant to be an optional but there is no such option in this parser
        Ok(Some(OptionTuple {
            action: None,
            option_string: arg_string.to_string(),
            sep: None,
            explicit_arg: None,
        }))
    }

    /// Number of arguments an option takes from the start of a pattern.
    fn match_argument(&self, action: usize, pattern: &[u8]) -> Result<usize, Stop> {
        let arguments = pattern.iter().take_while(|c| **c == b'A').count();
        match self.actions[action].nargs {
            Nargs::Zero => Ok(0),
            Nargs::One if arguments == 0 => Err(self.argument_error(action, "expected one argument")),
            Nargs::One => Ok(1),
            Nargs::Optional => Ok(arguments.min(1)),
            Nargs::ZeroOrMore => Ok(arguments),
        }
    }

    /// The values of an argument from the command line arguments it took.
    fn get_values(&self, action: usize, mut arg_strings: Vec<String>) -> Result<Vec<String>, Stop> {
        let argument = &self.actions[action];
        // For a positional, strip out the first '--'
        if !argument.is_option() {
            if let Some(separator) = arg_strings.iter().position(|arg| arg == "--") {
                arg_strings.remove(separator);
            }
        }

        // An optional argument produces a default when not present; so does a positional that takes any number
        if arg_strings.is_empty() && matches!(argument.nargs, Nargs::Optional | Nargs::ZeroOrMore) {
            let default = match argument.nargs {
                Nargs::Optional if argument.is_option() => None,
                Nargs::ZeroOrMore if argument.is_option() => None,
                _ => argument.default,
            };
            if let Some(default) = default {
                self.check_value(action, default)?;
                return Ok(vec![default.to_string()]);
            }
            return Ok(arg_strings);
        }

        for value in &arg_strings {
            self.check_value(action, value)?;
        }
        Ok(arg_strings)
    }

    /// A value must be one of the choices of its argument, if it has choices.
    fn check_value(&self, action: usize, value: &str) -> Result<(), Stop> {
        match self.actions[action].choices {
            Some(choices) if !choices.contains(&value) => {
                let choices: Vec<String> = choices.iter().map(|choice| pyfmt::str_repr(choice)).collect();
                Err(self.argument_error(
                    action,
                    format!(
                        "invalid choice: {} (choose from {})",
                        pyfmt::str_repr(value),
                        choices.join(", ")
                    ),
                ))
            }
            _ => Ok(()),
        }
    }

    /// Parse the arguments that follow the command name. `--help` and a usage error stop the parse.
    pub fn parse_args(&self, arg_strings: &[String]) -> Result<Namespace, Stop> {
        // Find all option indices, and determine the pattern of the arguments, which has an 'O' if there is an
        // option at an index, an 'A' if there is an argument, or a '-' if there is a '--'
        let mut option_string_indices = BTreeMap::new();
        let mut arg_strings_pattern = Vec::with_capacity(arg_strings.len());
        let mut arg_strings_iter = arg_strings.iter().enumerate();
        while let Some((index, arg_string)) = arg_strings_iter.next() {
            if arg_string == "--" {
                // All args after -- are non-options
                arg_strings_pattern.push(b'-');
                arg_strings_pattern.extend(arg_strings_iter.by_ref().map(|_| b'A'));
            } else {
                match self.parse_optional(arg_string)? {
                    None => arg_strings_pattern.push(b'A'),
                    Some(option_tuple) => {
                        option_string_indices.insert(index, option_tuple);
                        arg_strings_pattern.push(b'O');
                    }
                }
            }
        }

        let mut namespace = Namespace::default();
        for action in &self.actions {
            if let (true, Some(default)) = (action.is_option(), action.default) {
                namespace.values.insert(action.dest, vec![default.to_string()]);
            }
        }
        let mut parse = Parse {
            parser: self,
            arg_strings,
            arg_strings_pattern,
            option_string_indices,
            positionals: (0..self.actions.len())
                .filter(|index| !self.actions[*index].is_option())
                .collect(),
            extras: Vec::new(),
            namespace,
        };

        // Consume positionals and optionals alternately, until we have passed the last option string
        let mut start_index = 0;
        while let Some((&next_option_string_index, _)) = parse.option_string_indices.range(start_index..).next() {
            // Consume any positionals preceding the next option
            if start_index != next_option_string_index {
                let positionals_end_index = parse.consume_positionals(start_index)?;

                // Only try to parse the next optional if we didn't consume the option string during the
                // positionals parsing
                if positionals_end_index > start_index {
                    start_index = positionals_end_index;
                    continue;
                }
            }

            // If we consumed all the positionals we could and we're not at the index of an option string, there
            // were extra arguments
            if !parse.option_string_indices.contains_key(&start_index) {
                parse
                    .extras
                    .extend(arg_strings[start_index..next_option_string_index].iter().cloned());
                start_index = next_option_string_index;
            }

            // Consume the next optional and any arguments for it
            start_index = parse.consume_optional(start_index)?;
        }

        // Consume any positionals following the last optional
        let stop_index = parse.consume_positionals(start_index)?;

        // If we didn't consume all the argument strings, there were extras
        parse.extras.extend(arg_strings[stop_index..].iter().cloned());
        if !parse.extras.is_empty() {
            return Err(self.error(format!("unrecognized arguments: {}", parse.extras.join(" "))));
        }
        Ok(parse.namespace)
    }
}

impl Parse<'_> {
    /// Give an argument its values; the help option stops the parse with the help text.
    fn take_action(&mut self, action: usize, argument_strings: Vec<String>) -> Result<(), Stop> {
        let values = self.parser.get_values(action, argument_strings)?;
        let argument = &self.parser.actions[action];
        match argument.kind {
            Kind::Help => Err(Stop::Help(self.parser.help.to_string())),
            Kind::Store => {
                self.namespace.values.insert(argument.dest, values);
                Ok(())
            }
        }
    }

    /// Read the option at an index and the arguments it takes; the index after them.
    fn consume_optional(&mut self, start_index: usize) -> Result<usize, Stop> {
        let parser = self.parser;
        let Some(option_tuple) = self.option_string_indices.get(&start_index).cloned() else {
            return Ok(start_index + 1);
        };
        let OptionTuple {
            mut action,
            mut option_string,
            mut sep,
            mut explicit_arg,
        } = option_tuple;

        // Identify additional optionals in the same arg string (e.g. -xyz is the same as -x -y -z if no args are
        // required)
        let mut action_tuples: Vec<(usize, Vec<String>)> = Vec::new();
        let stop;
        loop {
            // If we found no optional action, skip it
            let Some(index) = action else {
                self.extras.push(self.arg_strings[start_index].clone());
                return Ok(start_index + 1);
            };

            // If there is no explicit argument, try to match the optional's string arguments with the following
            // strings
            let Some(explicit) = explicit_arg.clone() else {
                let start = start_index + 1;
                let arg_count =
                    parser.match_argument(index, &self.arg_strings_pattern[start.min(self.arg_strings.len())..])?;
                stop = start + arg_count;
                action_tuples.push((index, self.arg_strings[start..stop].to_vec()));
                break;
            };

            // If there is an explicit argument, try to match the optional's string arguments to only this
            let arg_count = parser.match_argument(index, b"A")?;
            let single_dash = option_string.chars().nth(1) != Some('-');
            if arg_count == 0 && single_dash && !explicit.is_empty() {
                // The action is a single-dash option and takes no arguments: try to parse more single-dash
                // options out of the tail of the option string
                if sep == Some("=") || explicit.starts_with('-') {
                    return Err(parser.argument_error(
                        index,
                        format!("ignored explicit argument {}", pyfmt::str_repr(&explicit)),
                    ));
                }
                action_tuples.push((index, Vec::new()));
                let mut tail = explicit.chars();
                let next_option = tail.next().map(|c| format!("-{c}")).unwrap_or_default();
                match parser.option_action(&next_option) {
                    Some(next_action) => {
                        action = Some(next_action);
                        option_string = next_option;
                        let tail = tail.as_str();
                        if tail.is_empty() {
                            sep = None;
                            explicit_arg = None;
                        } else if let Some(value) = tail.strip_prefix('=') {
                            sep = Some("=");
                            explicit_arg = Some(value.to_string());
                        } else {
                            sep = Some("");
                            explicit_arg = Some(tail.to_string());
                        }
                    }
                    None => {
                        self.extras.push(format!("-{explicit}"));
                        stop = start_index + 1;
                        break;
                    }
                }
            } else if arg_count == 1 {
                // The action expects exactly one argument: the option is matched
                stop = start_index + 1;
                action_tuples.push((index, vec![explicit]));
                break;
            } else {
                // A double-dash option did not use the explicit argument
                return Err(parser.argument_error(
                    index,
                    format!("ignored explicit argument {}", pyfmt::str_repr(&explicit)),
                ));
            }
        }

        // Add the optional to the list and return the index at which the optional's string args stopped
        for (action, args) in action_tuples {
            self.take_action(action, args)?;
        }
        Ok(stop)
    }

    /// Give the positionals that are left the arguments from an index on that they take; the index after them.
    fn consume_positionals(&mut self, mut start_index: usize) -> Result<usize, Stop> {
        // Match as many positionals as possible
        let selected_pattern = &self.arg_strings_pattern[start_index..];
        let nargs: Vec<Nargs> = self
            .positionals
            .iter()
            .map(|index| self.parser.actions[*index].nargs)
            .collect();
        let arg_counts = (1..=nargs.len())
            .rev()
            .find_map(|count| match_positionals(&nargs[..count], selected_pattern))
            .unwrap_or_default();

        // Slice off the appropriate arg strings for each positional and add the positional and its args to the
        // list
        let matched: Vec<usize> = self.positionals.drain(..arg_counts.len()).collect();
        for (action, arg_count) in matched.into_iter().zip(arg_counts) {
            let args = self.arg_strings[start_index..start_index + arg_count].to_vec();
            start_index += arg_count;
            self.take_action(action, args)?;
        }

        // The index at which the positionals' string args stopped
        Ok(start_index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FORMATS: [&str; 3] = ["human", "json", "github-actions"];

    fn parser() -> ArgumentParser {
        ArgumentParser::new(
            "prog",
            "usage: prog [-h] [--paths [PATHS ...]] [--format {human,json,github-actions}] [workspace]",
            "the help",
            vec![
                Argument::positional("workspace", Nargs::Optional).default("."),
                Argument::option("--paths", Nargs::ZeroOrMore),
                Argument::option("--format", Nargs::One)
                    .choices(&FORMATS)
                    .default("human"),
            ],
        )
    }

    fn files() -> ArgumentParser {
        ArgumentParser::new(
            "prog",
            "usage: prog [-h] [--format {human,json,github-actions}] [paths ...]",
            "the help",
            vec![
                Argument::positional("paths", Nargs::ZeroOrMore),
                Argument::option("--format", Nargs::One)
                    .choices(&FORMATS)
                    .default("human"),
            ],
        )
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn usage_error(parser: &ArgumentParser, arguments: &[&str]) -> String {
        match parser.parse_args(&strings(arguments)) {
            Err(Stop::Usage(text)) => text.rsplit_once("prog: error: ").unwrap().1.to_string(),
            other => panic!("no usage error: {other:?}"),
        }
    }

    #[test]
    fn defaults_and_values() {
        let args = parser().parse_args(&[]).unwrap();
        assert_eq!(args.value("workspace"), Some("."));
        assert_eq!(args.values("paths"), None);
        assert_eq!(args.value("format"), Some("human"));
        let args = parser()
            .parse_args(&strings(&["ws", "--paths", "a", "b", "--format=json"]))
            .unwrap();
        assert_eq!(args.value("workspace"), Some("ws"));
        assert_eq!(args.values("paths"), Some(strings(&["a", "b"]).as_slice()));
        assert_eq!(args.value("format"), Some("json"));
        let args = parser().parse_args(&strings(&["--paths", "--fo", "json"])).unwrap();
        assert_eq!(args.values("paths"), Some(&[][..]));
        assert_eq!(args.value("format"), Some("json"));
        let args = files().parse_args(&[]).unwrap();
        assert_eq!(args.values("paths"), Some(&[][..]));
    }

    #[test]
    fn positionals_end_at_the_first_option_after_them() {
        let args = files().parse_args(&strings(&["--format", "json", "a", "b"])).unwrap();
        assert_eq!(args.values("paths"), Some(strings(&["a", "b"]).as_slice()));
        let args = files().parse_args(&strings(&["a", "b", "--format", "json"])).unwrap();
        assert_eq!(args.values("paths"), Some(strings(&["a", "b"]).as_slice()));
        assert_eq!(
            usage_error(&files(), &["a", "--format", "json", "b"]),
            "unrecognized arguments: b"
        );
        assert_eq!(
            usage_error(&files(), &["a.yaml", "--foo", "b.yaml"]),
            "unrecognized arguments: --foo b.yaml"
        );
        assert_eq!(usage_error(&parser(), &["a", "b"]), "unrecognized arguments: b");
    }

    #[test]
    fn the_separator_and_what_is_no_option() {
        let args = files().parse_args(&strings(&["--", "--format"])).unwrap();
        assert_eq!(args.values("paths"), Some(strings(&["--format"]).as_slice()));
        let args = files().parse_args(&strings(&["--", "--", "a"])).unwrap();
        assert_eq!(args.values("paths"), Some(strings(&["--", "a"]).as_slice()));
        let args = files().parse_args(&strings(&["a", "--", "b"])).unwrap();
        assert_eq!(args.values("paths"), Some(strings(&["a", "b"]).as_slice()));
        let args = files().parse_args(&strings(&["-1", "-", "-2.5", "-a b", ""])).unwrap();
        assert_eq!(
            args.values("paths"),
            Some(strings(&["-1", "-", "-2.5", "-a b", ""]).as_slice())
        );
    }

    #[test]
    fn usage_errors() {
        assert_eq!(
            usage_error(&files(), &["--format", "x"]),
            "argument --format: invalid choice: 'x' (choose from 'human', 'json', 'github-actions')"
        );
        assert_eq!(
            usage_error(&files(), &["--format"]),
            "argument --format: expected one argument"
        );
        assert_eq!(
            usage_error(&files(), &["--format", "--help"]),
            "argument --format: expected one argument"
        );
        assert_eq!(usage_error(&files(), &["-x"]), "unrecognized arguments: -x");
        assert_eq!(usage_error(&files(), &["-f", "json"]), "unrecognized arguments: -f");
        assert_eq!(
            usage_error(&files(), &["--=x"]),
            "ambiguous option: --=x could match --help, --format"
        );
        assert_eq!(
            usage_error(&files(), &["--help=x"]),
            "argument -h/--help: ignored explicit argument 'x'"
        );
        assert_eq!(
            usage_error(&files(), &["-h=x"]),
            "argument -h/--help: ignored explicit argument 'x'"
        );
        assert_eq!(
            usage_error(&files(), &["-h-x"]),
            "argument -h/--help: ignored explicit argument '-x'"
        );
    }

    #[test]
    fn help_stops_the_parse_where_it_stands() {
        for arguments in [
            &["--help"][..],
            &["-h", "extra"],
            &["--h"],
            &["-hx"],
            &["-hh"],
            &["a", "-h", "--format", "x"],
        ] {
            assert_eq!(
                files().parse_args(&strings(arguments)).unwrap_err(),
                Stop::Help("the help".to_string()),
                "{arguments:?}"
            );
        }
        assert!(matches!(
            files().parse_args(&strings(&["--format", "x", "-h"])),
            Err(Stop::Usage(_))
        ));
    }
}
