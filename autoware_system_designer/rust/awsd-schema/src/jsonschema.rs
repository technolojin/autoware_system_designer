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

//! JSON Schema validation of design data, for the keywords the schema files of the design format use.
//!
//! The errors, their order and their messages follow python-jsonschema 4.10: a message is user-visible text, and
//! [`best_match`] picks the error to report by the order the errors come in. A keyword outside the supported
//! ones is an error of the schema, so a schema file that needs more is noticed instead of being half checked.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use awsd_base::{pyfmt, Map, Value};
use regex::Regex;

/// Draft of JSON Schema a schema is read as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dialect {
    /// `"$schema": "http://json-schema.org/draft-07/schema#"`: siblings of `$ref` are ignored.
    Draft7,
    /// No `$schema`, or the one of draft 2020-12: `$ref` is a keyword among the others.
    Draft202012,
}

const DRAFT7_ID: &str = "http://json-schema.org/draft-07/schema";
const DRAFT202012_ID: &str = "https://json-schema.org/draft/2020-12/schema";

/// Keywords that state nothing about an instance.
const ANNOTATIONS: [&str; 7] = [
    "title",
    "description",
    "default",
    "$schema",
    "$id",
    "definitions",
    "$comment",
];

/// Keywords whose errors lose against any other error at the same depth.
const WEAK_MATCHES: [&str; 2] = ["anyOf", "oneOf"];

/// Nesting of subschemas beyond which validation fails, as the Python validator fails at the recursion limit of
/// the interpreter: it spends three of its thousand frames per subschema, on top of those of its caller. A schema
/// that refers to itself without consuming the instance ends here too.
const MAX_DEPTH: usize = 320;

const TYPE_NAMES: [&str; 7] = ["array", "boolean", "integer", "null", "number", "object", "string"];

/// An instance was invalid under a schema.
#[derive(Clone, Debug, PartialEq)]
pub struct ValidationError {
    pub message: String,
    /// Keys and indices from the instance to the invalid value; for an error in a `context`, from the instance
    /// of the error that holds it.
    pub path: Vec<Value>,
    /// Keyword that failed; None for the `false` schema.
    pub validator: Option<String>,
    /// Errors of the subschemas of a failed `anyOf` or `oneOf`.
    pub context: Vec<ValidationError>,
    /// True when the instance has a type the `type` of the failing schema names.
    matches_type: bool,
    /// False until the schema frame that yields the error has set `validator` and `matches_type`.
    detailed: bool,
}

impl ValidationError {
    fn new(message: String) -> Self {
        ValidationError {
            message,
            path: Vec::new(),
            validator: None,
            context: Vec::new(),
            matches_type: false,
            detailed: false,
        }
    }

    /// Sort key of [`best_match`]: a shallow error wins, then one of a keyword that is not weak, then one whose
    /// instance is not of the type its schema names.
    fn relevance(&self) -> (i64, bool, bool, bool) {
        let weak = self
            .validator
            .as_deref()
            .map_or(false, |validator| WEAK_MATCHES.contains(&validator));
        (-(self.path.len() as i64), !weak, false, !self.matches_type)
    }
}

/// The error [`best_match`] picks, with its path from the root of the instance.
#[derive(Clone, Debug, PartialEq)]
pub struct BestMatch<'a> {
    pub error: &'a ValidationError,
    pub absolute_path: Vec<Value>,
}

/// The error that appears to be the best match among the given errors, None if there is none.
///
/// Errors that are higher up in the instance (a shorter `path`) are better matches, since they indicate "more"
/// is wrong with the instance. If the resulting match is either `oneOf` or `anyOf`, the *opposite* assumption
/// is made: the deepest error of its context is picked, since these keywords only need to match once, unless
/// the context has no single most relevant error.
pub fn best_match(errors: &[ValidationError]) -> Option<BestMatch<'_>> {
    let mut best = errors.first()?;
    for error in errors {
        // The first of the most relevant errors.
        if error.relevance() > best.relevance() {
            best = error;
        }
    }
    let mut absolute_path = best.path.clone();

    while let Some(first) = best.context.first() {
        // The first of the least relevant errors, unless another one is as relevant.
        let mut smallest = first;
        for error in &best.context {
            if error.relevance() < smallest.relevance() {
                smallest = error;
            }
        }
        let key = smallest.relevance();
        if best.context.iter().filter(|error| error.relevance() == key).count() >= 2 {
            break;
        }
        best = smallest;
        absolute_path.extend(best.path.iter().cloned());
    }
    Some(BestMatch {
        error: best,
        absolute_path,
    })
}

/// A schema checked for the supported keywords, ready to validate instances.
#[derive(Debug)]
pub struct Validator {
    schema: Arc<Value>,
    dialect: Dialect,
    patterns: HashMap<String, Regex>,
}

impl Validator {
    /// Validator of a schema; fails with a description when the schema uses what this validator does not hold.
    pub fn new(schema: Arc<Value>) -> Result<Validator, String> {
        let dialect = dialect_of(schema.get("$schema"))?.unwrap_or(Dialect::Draft202012);
        let mut check = SchemaCheck {
            root: &schema,
            dialect,
            patterns: HashMap::new(),
            checked_refs: HashSet::new(),
        };
        check.schema(&schema, "#", true)?;
        let patterns = check.patterns;
        Ok(Validator {
            schema,
            dialect,
            patterns,
        })
    }

    pub fn schema(&self) -> &Value {
        &self.schema
    }

    pub fn dialect(&self) -> Dialect {
        self.dialect
    }

    /// Every error of an instance, in the order the keywords of the schema are written.
    ///
    /// Fails where the Python validator raises: the text is the one of the exception.
    pub fn iter_errors(&self, instance: &Value) -> Result<Vec<ValidationError>, String> {
        self.errors(instance, &self.schema, false, 0)
    }

    pub fn is_valid(&self, instance: &Value) -> Result<bool, String> {
        self.valid(instance, &self.schema, 0)
    }

    /// True when a schema yields no error; the search stops at the first one.
    fn valid(&self, instance: &Value, schema: &Value, depth: usize) -> Result<bool, String> {
        Ok(self.errors(instance, schema, true, depth + 1)?.is_empty())
    }

    /// Errors of an instance under a schema; with `first_only`, nothing is evaluated past the first error.
    fn errors(
        &self,
        instance: &Value,
        schema: &Value,
        first_only: bool,
        depth: usize,
    ) -> Result<Vec<ValidationError>, String> {
        if depth > MAX_DEPTH {
            return Err("maximum recursion depth exceeded".to_string());
        }
        let schema = match schema {
            Value::Bool(true) => return Ok(Vec::new()),
            Value::Bool(false) => {
                let mut error = ValidationError::new(format!("False schema does not allow {}", instance.py_repr()));
                error.detailed = true;
                return Ok(vec![error]);
            }
            Value::Map(schema) => schema,
            other => return Err(format!("{} is not a schema", other.py_repr())),
        };

        let at = At {
            instance,
            schema,
            first_only,
            depth,
        };
        let mut out = Vec::new();
        if self.dialect == Dialect::Draft7 {
            if let Some(reference) = schema.get_some("$ref") {
                self.keyword("$ref", reference, at, &mut out)?;
                return Ok(out);
            }
        }
        for (keyword, value) in schema {
            let Some(keyword) = keyword.as_str() else {
                continue;
            };
            let start = out.len();
            self.keyword(keyword, value, at, &mut out)?;
            for error in out.iter_mut().skip(start).filter(|error| !error.detailed) {
                error.validator = Some(keyword.to_string());
                error.matches_type = matches_type(instance, schema);
                error.detailed = true;
            }
            if first_only && !out.is_empty() {
                break;
            }
        }
        Ok(out)
    }

    /// Errors of a subschema, each with `path` put before its own.
    ///
    /// A null key adds nothing to a path: the Python validator reads it as no path given.
    fn descend(
        &self,
        instance: &Value,
        schema: &Value,
        path: Option<&Value>,
        first_only: bool,
        depth: usize,
        out: &mut Vec<ValidationError>,
    ) -> Result<(), String> {
        let mut errors = self.errors(instance, schema, first_only, depth + 1)?;
        if let Some(path) = path.filter(|path| !path.is_null()) {
            for error in &mut errors {
                error.path.insert(0, path.clone());
            }
        }
        out.append(&mut errors);
        Ok(())
    }

    /// Errors of one keyword of a schema. A keyword that applies subschemas has a function of its own, so the
    /// stack of a deep instance holds no more than what that keyword needs.
    fn keyword(&self, keyword: &str, value: &Value, at: At, out: &mut Vec<ValidationError>) -> Result<(), String> {
        match keyword {
            "$ref" => self.reference(value, at, out),
            "additionalProperties" => self.additional_properties(value, at, out),
            "allOf" => self.all_of(value, at, out),
            "anyOf" => self.any_of(value, at, out),
            "oneOf" => self.one_of(value, at, out),
            "if" => self.if_then_else(value, at, out),
            "items" => self.items(value, at, out),
            "not" => self.not(value, at, out),
            "properties" => self.properties(value, at, out),
            _ => self.assertion(keyword, value, at, out),
        }
    }

    fn reference(&self, value: &Value, at: At, out: &mut Vec<ValidationError>) -> Result<(), String> {
        let reference = value
            .as_str()
            .ok_or_else(|| format!("{} is no reference", value.py_repr()))?;
        let resolved = resolve_ref(&self.schema, reference)?;
        self.descend(at.instance, resolved, None, at.first_only, at.depth, out)
    }

    fn additional_properties(&self, value: &Value, at: At, out: &mut Vec<ValidationError>) -> Result<(), String> {
        let Value::Map(object) = at.instance else {
            return Ok(());
        };
        let properties = at.schema.get("properties").and_then(Value::as_map);
        // In the order of the instance: python-jsonschema walks the additional properties as a set, in an
        // order that changes from run to run.
        let extras: Vec<&Value> = object
            .keys()
            .filter(|key| !properties.map_or(false, |properties| properties.contains(key)))
            .collect();
        if value.is_map() {
            for extra in extras {
                if let Some(item) = object.get_key(extra) {
                    self.descend(item, value, Some(extra), at.first_only, at.depth, out)?;
                }
                if at.done(out) {
                    return Ok(());
                }
            }
        } else if !value.truthy() && !extras.is_empty() {
            let verb = if extras.len() == 1 { "was" } else { "were" };
            let names: Vec<String> = sorted_keys(extras)?.iter().map(|extra| extra.py_repr()).collect();
            out.push(ValidationError::new(format!(
                "Additional properties are not allowed ({} {verb} unexpected)",
                names.join(", ")
            )));
        }
        Ok(())
    }

    fn all_of(&self, value: &Value, at: At, out: &mut Vec<ValidationError>) -> Result<(), String> {
        for subschema in value.items() {
            self.descend(at.instance, subschema, None, at.first_only, at.depth, out)?;
            if at.done(out) {
                break;
            }
        }
        Ok(())
    }

    fn any_of(&self, value: &Value, at: At, out: &mut Vec<ValidationError>) -> Result<(), String> {
        let mut all_errors = Vec::new();
        for subschema in value.items() {
            let mut errors = self.errors(at.instance, subschema, false, at.depth + 1)?;
            if errors.is_empty() {
                return Ok(());
            }
            all_errors.append(&mut errors);
        }
        out.push(no_schema_matches(at.instance, all_errors));
        Ok(())
    }

    fn one_of(&self, value: &Value, at: At, out: &mut Vec<ValidationError>) -> Result<(), String> {
        let subschemas = value.items();
        let mut all_errors = Vec::new();
        let mut first_valid = None;
        for (index, subschema) in subschemas.iter().enumerate() {
            let mut errors = self.errors(at.instance, subschema, false, at.depth + 1)?;
            if errors.is_empty() {
                first_valid = Some(index);
                break;
            }
            all_errors.append(&mut errors);
        }
        let Some(first_valid) = first_valid else {
            out.push(no_schema_matches(at.instance, all_errors));
            return Ok(());
        };
        let mut more_valid = Vec::new();
        for subschema in subschemas.iter().skip(first_valid + 1) {
            if self.valid(at.instance, subschema, at.depth)? {
                more_valid.push(subschema);
            }
        }
        if !more_valid.is_empty() {
            more_valid.extend(subschemas.get(first_valid));
            let reprs: Vec<String> = more_valid.iter().map(|subschema| subschema.py_repr()).collect();
            out.push(ValidationError::new(format!(
                "{} is valid under each of {}",
                at.instance.py_repr(),
                reprs.join(", ")
            )));
        }
        Ok(())
    }

    fn if_then_else(&self, value: &Value, at: At, out: &mut Vec<ValidationError>) -> Result<(), String> {
        let branch = if self.valid(at.instance, value, at.depth)? {
            "then"
        } else {
            "else"
        };
        match at.schema.get(branch) {
            Some(subschema) => self.descend(at.instance, subschema, None, at.first_only, at.depth, out),
            None => Ok(()),
        }
    }

    fn items(&self, value: &Value, at: At, out: &mut Vec<ValidationError>) -> Result<(), String> {
        let Value::List(array) = at.instance else {
            return Ok(());
        };
        match (self.dialect, value) {
            (Dialect::Draft7, Value::List(subschemas)) => {
                for (index, (item, subschema)) in array.iter().zip(subschemas).enumerate() {
                    self.descend(item, subschema, Some(&Value::from(index)), at.first_only, at.depth, out)?;
                    if at.done(out) {
                        break;
                    }
                }
            }
            (Dialect::Draft202012, Value::Bool(false)) if !array.is_empty() => {
                out.push(ValidationError::new(format!(
                    "Expected at most 0 items, but found {}",
                    array.len()
                )));
            }
            _ => {
                for (index, item) in array.iter().enumerate() {
                    self.descend(item, value, Some(&Value::from(index)), at.first_only, at.depth, out)?;
                    if at.done(out) {
                        break;
                    }
                }
            }
        }
        Ok(())
    }

    fn not(&self, value: &Value, at: At, out: &mut Vec<ValidationError>) -> Result<(), String> {
        if self.valid(at.instance, value, at.depth)? {
            out.push(ValidationError::new(format!(
                "{} should not be valid under {}",
                at.instance.py_repr(),
                value.py_repr()
            )));
        }
        Ok(())
    }

    fn properties(&self, value: &Value, at: At, out: &mut Vec<ValidationError>) -> Result<(), String> {
        let (Value::Map(object), Value::Map(properties)) = (at.instance, value) else {
            return Ok(());
        };
        for (property, subschema) in properties {
            if let Some(item) = object.get_key(property) {
                self.descend(item, subschema, Some(property), at.first_only, at.depth, out)?;
                if at.done(out) {
                    break;
                }
            }
        }
        Ok(())
    }

    /// Errors of a keyword that states something about the instance itself.
    #[inline(never)]
    fn assertion(&self, keyword: &str, value: &Value, at: At, out: &mut Vec<ValidationError>) -> Result<(), String> {
        let instance = at.instance;
        let mut fail = |message: String| out.push(ValidationError::new(message));
        match keyword {
            "const" => {
                if !equal(instance, value) {
                    fail(format!("{} was expected", value.py_repr()));
                }
            }
            "enum" => {
                let enums = value.items();
                let listed = if *instance == Value::Int(0) || *instance == Value::Int(1) {
                    enums.iter().any(|each| unbool_equal(instance, each))
                } else {
                    enums.contains(instance)
                };
                if !listed {
                    fail(format!("{} is not one of {}", instance.py_repr(), value.py_repr()));
                }
            }
            "maxItems" => {
                if instance.as_list().map_or(false, |array| exceeds(array.len(), value)) {
                    fail(format!("{} is too long", instance.py_repr()));
                }
            }
            "minItems" => {
                if instance
                    .as_list()
                    .map_or(false, |array| falls_short(array.len(), value))
                {
                    fail(format!("{} is too short", instance.py_repr()));
                }
            }
            "maxProperties" => {
                if instance.as_map().map_or(false, |object| exceeds(object.len(), value)) {
                    fail(format!("{} has too many properties", instance.py_repr()));
                }
            }
            "minProperties" => {
                if instance
                    .as_map()
                    .map_or(false, |object| falls_short(object.len(), value))
                {
                    fail(format!("{} does not have enough properties", instance.py_repr()));
                }
            }
            "maximum" => {
                if is_type(instance, "number") && compare(instance, value) == Some(Ordering::Greater) {
                    fail(format!(
                        "{} is greater than the maximum of {}",
                        instance.py_repr(),
                        value.py_repr()
                    ));
                }
            }
            "minimum" => {
                if is_type(instance, "number") && compare(instance, value) == Some(Ordering::Less) {
                    fail(format!(
                        "{} is less than the minimum of {}",
                        instance.py_repr(),
                        value.py_repr()
                    ));
                }
            }
            "pattern" => {
                if let (Value::Str(text), Value::Str(pattern)) = (instance, value) {
                    let regex = self
                        .patterns
                        .get(pattern)
                        .ok_or_else(|| format!("pattern {pattern:?} is not compiled"))?;
                    if !regex.is_match(text) {
                        fail(format!("{} does not match {}", instance.py_repr(), value.py_repr()));
                    }
                }
            }
            "required" => {
                let Value::Map(object) = instance else {
                    return Ok(());
                };
                for property in value.items() {
                    if !object.contains(property) {
                        fail(format!("{} is a required property", property.py_repr()));
                        if at.first_only {
                            break;
                        }
                    }
                }
            }
            "type" => {
                let types: Vec<&str> = match value {
                    Value::Str(name) => vec![name.as_str()],
                    other => other.items().iter().filter_map(Value::as_str).collect(),
                };
                if !types.iter().any(|name| is_type(instance, name)) {
                    let reprs: Vec<String> = types.iter().map(|name| pyfmt::str_repr(name)).collect();
                    fail(format!("{} is not of type {}", instance.py_repr(), reprs.join(", ")));
                }
            }
            "uniqueItems" => {
                if value.truthy() && instance.as_list().map_or(false, |array| !uniq(array)) {
                    fail(format!("{} has non-unique elements", instance.py_repr()));
                }
            }
            // Annotations, and `then`/`else`, which `if` reads.
            _ => {}
        }
        Ok(())
    }
}

/// Place of a keyword: the instance it is asked about and the schema that holds it.
#[derive(Clone, Copy)]
struct At<'a> {
    instance: &'a Value,
    schema: &'a Map,
    /// Nothing is evaluated past the first error.
    first_only: bool,
    depth: usize,
}

impl At<'_> {
    fn done(&self, out: &[ValidationError]) -> bool {
        self.first_only && !out.is_empty()
    }
}

/// The error of an `anyOf` or `oneOf` none of whose subschemas holds, with their errors as context.
fn no_schema_matches(instance: &Value, context: Vec<ValidationError>) -> ValidationError {
    let mut error = ValidationError::new(format!(
        "{} is not valid under any of the given schemas",
        instance.py_repr()
    ));
    error.context = context;
    error
}

/// True when the instance has a type the `type` keyword of the schema names.
fn matches_type(instance: &Value, schema: &Map) -> bool {
    match schema.get("type") {
        Some(Value::Str(name)) => is_type(instance, name),
        Some(Value::List(names)) => names
            .iter()
            .filter_map(Value::as_str)
            .any(|name| is_type(instance, name)),
        _ => false,
    }
}

/// True when the instance is of a JSON Schema type; a bool is no number and a float without fraction an integer.
fn is_type(instance: &Value, name: &str) -> bool {
    match name {
        "array" => instance.is_list(),
        "boolean" => instance.is_bool(),
        "integer" => match instance {
            Value::Int(_) => true,
            Value::Float(f) => f.is_finite() && f.fract() == 0.0,
            _ => false,
        },
        "null" => instance.is_null(),
        "number" => instance.is_int() || instance.is_float(),
        "object" => instance.is_map(),
        "string" => instance.is_str(),
        _ => false,
    }
}

fn exceeds(length: usize, limit: &Value) -> bool {
    compare(&Value::from(length), limit) == Some(Ordering::Greater)
}

fn falls_short(length: usize, limit: &Value) -> bool {
    compare(&Value::from(length), limit) == Some(Ordering::Less)
}

/// Order of two numbers; None when one is no number or not a number.
fn compare(one: &Value, two: &Value) -> Option<Ordering> {
    match (one, two) {
        (Value::Int(a), Value::Int(b)) => Some(a.cmp(b)),
        _ => one.as_f64()?.partial_cmp(&two.as_f64()?),
    }
}

/// Equality in which a bool equals only a bool: `True` is not `1`.
fn unbool_equal(one: &Value, two: &Value) -> bool {
    match (one, two) {
        (Value::Bool(a), Value::Bool(b)) => a == b,
        (Value::Bool(_), _) | (_, Value::Bool(_)) => false,
        _ => one == two,
    }
}

/// Equality of two JSON values: as the values compare, but a bool equals only a bool, at any depth.
fn equal(one: &Value, two: &Value) -> bool {
    match (one, two) {
        (Value::Str(_), _) | (_, Value::Str(_)) => one == two,
        (Value::List(a), Value::List(b)) => a.len() == b.len() && a.iter().zip(b).all(|(i, j)| equal(i, j)),
        (Value::Map(a), Value::Map(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(key, value)| b.get_key(key).map_or(false, |other| equal(value, other)))
        }
        _ => unbool_equal(one, two),
    }
}

/// True when no two elements are equal.
///
/// The Python validator sorts the elements and compares neighbours, and compares every pair only when the
/// elements do not sort. Elements that sort as equal without being equal here, `[1]` and `[True]`, can keep two
/// equal elements apart, which then pass as unique; the same is done here.
fn uniq(container: &[Value]) -> bool {
    match sorted(container.iter().collect(), true) {
        Ok(sorted) => sorted.windows(2).all(|pair| !equal(pair[0], pair[1])),
        Err(_) => container
            .iter()
            .enumerate()
            .all(|(index, element)| !container.iter().take(index).any(|seen| equal(seen, element))),
    }
}

/// `one < two` in Python; None where the comparison raises a `TypeError`.
///
/// An element of the container itself (`top`) that is a bool compares with nothing: the Python validator puts
/// an object without order in its place.
fn less(one: &Value, two: &Value, top: bool) -> Option<bool> {
    match (one, two) {
        (Value::Bool(_), _) | (_, Value::Bool(_)) if top => None,
        (Value::Str(a), Value::Str(b)) => Some(a < b),
        (Value::List(a), Value::List(b)) => match a.iter().zip(b).find(|(i, j)| i != j) {
            Some((i, j)) => less(i, j, false),
            None => Some(a.len() < b.len()),
        },
        (Value::Bool(_) | Value::Int(_) | Value::Float(_), Value::Bool(_) | Value::Int(_) | Value::Float(_)) => {
            Some(compare(&number(one), &number(two)) == Some(Ordering::Less))
        }
        _ => None,
    }
}

/// The values as `sorted()` orders them, or the two values whose comparison raises a `TypeError`.
///
/// The comparisons are those of CPython's sort of a list of fewer than 64 elements: the run the list starts
/// with, then a binary insertion of each further element. A longer list is sorted in the same way, where
/// CPython merges runs and may compare other pairs. With `top`, a bool among the values compares with nothing.
fn sorted(mut list: Vec<&Value>, top: bool) -> Result<Vec<&Value>, (&Value, &Value)> {
    let before = |one, two| less(one, two, top).ok_or((one, two));
    if list.len() < 2 {
        return Ok(list);
    }
    let descending = before(list[1], list[0])?;
    let mut run = 2;
    while run < list.len() && before(list[run], list[run - 1])? == descending {
        run += 1;
    }
    if descending {
        list[..run].reverse();
    }
    for start in run..list.len() {
        let pivot = list[start];
        let (mut left, mut right) = (0, start);
        while left < right {
            let middle = left + ((right - left) >> 1);
            if before(pivot, list[middle])? {
                right = middle;
            } else {
                left = middle + 1;
            }
        }
        list[left..=start].rotate_right(1);
    }
    Ok(list)
}

/// Keys of a mapping sorted as `sorted()` sorts them: strings by code point, numbers by value.
///
/// Keys of several kinds do not compare; the failure is the text of the `TypeError` of the comparison.
fn sorted_keys(keys: Vec<&Value>) -> Result<Vec<&Value>, String> {
    sorted(keys, false).map_err(|(one, two)| {
        format!(
            "'<' not supported between instances of '{}' and '{}'",
            one.py_type_name(),
            two.py_type_name()
        )
    })
}

/// A number as it is, a bool as the integer it equals.
fn number(value: &Value) -> Value {
    match value {
        Value::Bool(flag) => Value::Int(i64::from(*flag)),
        other => other.clone(),
    }
}

/// Schema a local reference (`#/definitions/name`) names in the root schema.
fn resolve_ref<'a>(root: &'a Value, reference: &str) -> Result<&'a Value, String> {
    let Some(fragment) = reference.strip_prefix('#') else {
        return Err(format!(
            "unsupported '$ref' {reference:?}: only references into the same schema ('#/...')"
        ));
    };
    if fragment.contains('%') {
        return Err(format!("unsupported '$ref' {reference:?}: percent-encoded"));
    }
    let fragment = fragment.trim_start_matches('/');
    let mut document = root;
    for part in fragment.split('/').filter(|_| !fragment.is_empty()) {
        let part = part.replace("~1", "/").replace("~0", "~");
        let found = match document {
            Value::Map(map) => map.get(&part),
            Value::List(list) => part.parse::<usize>().ok().and_then(|index| list.get(index)),
            _ => None,
        };
        document = found.ok_or_else(|| format!("Unresolvable JSON pointer: {}", pyfmt::str_repr(fragment)))?;
    }
    Ok(document)
}

/// Dialect a `$schema` names; None when the schema names none.
fn dialect_of(declared: Option<&Value>) -> Result<Option<Dialect>, String> {
    let Some(declared) = declared else {
        return Ok(None);
    };
    let name = declared.as_str().unwrap_or_default();
    match name.strip_suffix('#').unwrap_or(name) {
        DRAFT7_ID => Ok(Some(Dialect::Draft7)),
        DRAFT202012_ID => Ok(Some(Dialect::Draft202012)),
        _ => Err(format!(
            "unsupported '$schema' {}: draft-07 and 2020-12 are read",
            declared.py_repr()
        )),
    }
}

/// Check of a schema before use: every keyword is a supported one with a value of the expected shape.
struct SchemaCheck<'a> {
    root: &'a Value,
    dialect: Dialect,
    patterns: HashMap<String, Regex>,
    checked_refs: HashSet<String>,
}

impl SchemaCheck<'_> {
    fn schema(&mut self, schema: &Value, at: &str, is_root: bool) -> Result<(), String> {
        let schema = match schema {
            Value::Bool(_) => return Ok(()),
            Value::Map(schema) => schema,
            other => return Err(format!("{at}: {} is not a schema", other.py_repr())),
        };
        if !is_root {
            if schema.contains_key("$id") {
                return Err(format!("{at}: unsupported keyword '$id' below the root of a schema"));
            }
            if dialect_of(schema.get("$schema"))?.map_or(false, |dialect| dialect != self.dialect) {
                return Err(format!(
                    "{at}: unsupported '$schema' of another draft than the root of the schema"
                ));
            }
        }
        if self.dialect == Dialect::Draft7 {
            if let Some(reference) = schema.get_some("$ref") {
                return self.reference(reference, at);
            }
        }
        for (keyword, value) in schema {
            let Some(keyword) = keyword.as_str() else {
                return Err(format!("{at}: keyword {} is no string", keyword.py_repr()));
            };
            let here = format!("{at}/{keyword}");
            match keyword {
                "$ref" => self.reference(value, at)?,
                "additionalProperties" | "not" | "if" | "then" | "else" => self.schema(value, &here, false)?,
                "allOf" | "anyOf" | "oneOf" => self.schemas(value, &here)?,
                "const" => {}
                "definitions" => self.schema_map(value, &here)?,
                "enum" => {
                    if !value.is_list() {
                        return Err(format!("{here}: {} is not a list", value.py_repr()));
                    }
                }
                "items" => match (self.dialect, value) {
                    (Dialect::Draft7, Value::List(_)) => self.schemas(value, &here)?,
                    _ => self.schema(value, &here, false)?,
                },
                "maxItems" | "minItems" | "maxProperties" | "minProperties" => {
                    if !matches!(value, Value::Int(limit) if *limit >= 0) {
                        return Err(format!("{here}: {} is not a non-negative integer", value.py_repr()));
                    }
                }
                "maximum" | "minimum" => {
                    if !is_type(value, "number") {
                        return Err(format!("{here}: {} is not a number", value.py_repr()));
                    }
                }
                "pattern" => {
                    let Value::Str(pattern) = value else {
                        return Err(format!("{here}: {} is not a string", value.py_repr()));
                    };
                    if !self.patterns.contains_key(pattern) {
                        let regex = python_pattern(pattern).map_err(|error| format!("{here}: {error}"))?;
                        self.patterns.insert(pattern.clone(), regex);
                    }
                }
                "properties" => self.schema_map(value, &here)?,
                "required" => {
                    if !value.as_list().map_or(false, |names| names.iter().all(Value::is_str)) {
                        return Err(format!("{here}: {} is not a list of strings", value.py_repr()));
                    }
                }
                "type" => {
                    let known = |name: &Value| name.as_str().map_or(false, |name| TYPE_NAMES.contains(&name));
                    let valid = match value {
                        Value::List(names) => !names.is_empty() && names.iter().all(known),
                        name => known(name),
                    };
                    if !valid {
                        return Err(format!("{here}: {} names no type", value.py_repr()));
                    }
                }
                "uniqueItems" => {
                    if !value.is_bool() {
                        return Err(format!("{here}: {} is not a boolean", value.py_repr()));
                    }
                }
                annotation if ANNOTATIONS.contains(&annotation) => {}
                unsupported => return Err(format!("{at}: unsupported keyword {}", pyfmt::str_repr(unsupported))),
            }
        }
        Ok(())
    }

    fn schemas(&mut self, value: &Value, at: &str) -> Result<(), String> {
        let Value::List(subschemas) = value else {
            return Err(format!("{at}: {} is not a list of schemas", value.py_repr()));
        };
        if subschemas.is_empty() {
            return Err(format!("{at}: [] holds no schema"));
        }
        for (index, subschema) in subschemas.iter().enumerate() {
            self.schema(subschema, &format!("{at}/{index}"), false)?;
        }
        Ok(())
    }

    fn schema_map(&mut self, value: &Value, at: &str) -> Result<(), String> {
        let Value::Map(subschemas) = value else {
            return Err(format!("{at}: {} is not a mapping of schemas", value.py_repr()));
        };
        for (name, subschema) in subschemas {
            self.schema(subschema, &format!("{at}/{name}"), false)?;
        }
        Ok(())
    }

    fn reference(&mut self, value: &Value, at: &str) -> Result<(), String> {
        let Value::Str(reference) = value else {
            return Err(format!("{at}/$ref: {} is not a string", value.py_repr()));
        };
        if self.checked_refs.insert(reference.clone()) {
            let root = self.root;
            let resolved = resolve_ref(root, reference).map_err(|error| format!("{at}/$ref: {error}"))?;
            self.schema(resolved, reference, reference == "#")?;
        }
        Ok(())
    }
}

/// Regular expression of the `regex` crate that searches as Python's `re.search` does for `pattern`.
///
/// Only syntax that means the same in both is taken: literals, `.`, classes, groups, alternation, quantifiers,
/// `^`, `\d`, escaped punctuation and a final `$`, which in Python also matches before a newline that ends the
/// text. Anything else is refused, so a pattern is never read in another sense than Python reads it.
pub fn python_pattern(pattern: &str) -> Result<Regex, String> {
    let unsupported = |what: &str| format!("unsupported pattern {}: {what}", pyfmt::str_repr(pattern));
    let chars: Vec<char> = pattern.chars().collect();
    let mut translated = String::new();
    let mut index = 0;
    let mut in_class = false;
    let mut class_start = 0;
    let mut after_quantifier = false;
    while index < chars.len() {
        let c = chars[index];
        let next = chars.get(index + 1).copied();
        let quantified = after_quantifier;
        after_quantifier = !in_class && matches!(c, '*' | '+' | '?' | '}');
        match c {
            '\\' => {
                let Some(escaped) = next else {
                    return Err(unsupported("a trailing backslash"));
                };
                if !(escaped.is_ascii_punctuation() || matches!(escaped, 'd' | 'n' | 't' | 'r')) {
                    return Err(unsupported(&format!("the escape '\\{escaped}'")));
                }
                translated.push(c);
                translated.push(escaped);
                after_quantifier = false;
                index += 2;
                continue;
            }
            '[' if in_class => return Err(unsupported("'[' inside a character class")),
            '[' => {
                in_class = true;
                class_start = if next == Some('^') { index + 2 } else { index + 1 };
            }
            ']' if in_class && index > class_start => in_class = false,
            '&' | '-' | '~' if in_class && next == Some(c) => {
                return Err(unsupported(&format!("'{c}{c}' inside a character class")));
            }
            '(' if !in_class && next == Some('?') && chars.get(index + 2) != Some(&':') => {
                return Err(unsupported("a group other than '(...)' and '(?:...)'"));
            }
            '+' if !in_class && quantified => return Err(unsupported("a possessive quantifier")),
            '$' if !in_class => {
                if index + 1 != chars.len() {
                    return Err(unsupported("'$' before the end of the pattern"));
                }
                translated.push_str(r"(?:\n?\z)");
                index += 1;
                continue;
            }
            _ => {}
        }
        translated.push(c);
        index += 1;
    }
    Regex::new(&translated).map_err(|error| unsupported(&error.to_string()))
}
