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

//! Helpers of the pipeline tests: change a staged design file, read what a build exported.
//!
//! A test edits a design the way a designer would: it loads the YAML document, changes it and writes it back
//! (`edit_yaml`), or replaces a piece of the text (`replace_in_file`). Documents are `Value`s; `ValueExt` gives
//! the subscripting a test needs, and each of its readers panics with the missing key, as a test should.

use std::path::Path;

use awsd_base::log::{Level, Record};
use awsd_base::yaml::{self, DumpOptions, Flavor};
use awsd_base::Value;

/// The value a YAML text states, as `yaml.safe_load` reads it; the literal of a test.
pub fn yaml(text: &str) -> Value {
    yaml::load(text, Flavor::Safe).unwrap_or_else(|error| panic!("YAML of a test: {}", error.message))
}

/// The text of a file.
pub fn read_text(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// Writes a file, with the directories above it.
pub fn write_text(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap_or_else(|error| panic!("{}: {error}", parent.display()));
    }
    std::fs::write(path, content).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
}

/// The document of a YAML file.
pub fn load_yaml(path: &Path) -> Value {
    yaml::load(&read_text(path), Flavor::Safe).unwrap_or_else(|error| panic!("{}: {}", path.display(), error.message))
}

/// Writes a document as `yaml.safe_dump(value, sort_keys=False)` does.
pub fn dump_yaml(path: &Path, value: &Value) {
    let options = DumpOptions {
        sort_keys: false,
        ..Default::default()
    };
    write_text(path, &yaml::dump(value, &options));
}

/// Loads a YAML file, changes its document and writes it back.
pub fn edit_yaml(path: &Path, change: impl FnOnce(&mut Value)) {
    let mut document = load_yaml(path);
    change(&mut document);
    dump_yaml(path, &document);
}

/// Replaces every occurrence of a text in a file; the text has to be there.
pub fn replace_in_file(path: &Path, from: &str, to: &str) {
    let content = read_text(path);
    assert!(content.contains(from), "{} does not hold {from:?}", path.display());
    write_text(path, &content.replace(from, to));
}

/// What a run prints on stderr at a print level: the messages of the records from that level up, one a line.
pub fn stderr_at(records: &[Record], print_level: Level) -> String {
    let mut text = String::new();
    for record in records.iter().filter(|record| record.level >= print_level) {
        text.push_str(&record.message);
        text.push('\n');
    }
    text
}

/// Subscripting of a document in a test.
pub trait ValueExt {
    /// `value[key]` of a mapping.
    fn at(&self, key: &str) -> &Value;
    /// `value[key]` of a mapping, to change it.
    fn at_mut(&mut self, key: &str) -> &mut Value;
    /// `value[index]` of a list.
    fn nth(&self, index: usize) -> &Value;
    /// `value[index]` of a list, to change it.
    fn nth_mut(&mut self, index: usize) -> &mut Value;
    /// The text a string value holds.
    fn text(&self) -> &str;
    /// The items of a list.
    fn list(&self) -> &[Value];
    /// `value[key] = item` of a mapping.
    fn set(&mut self, key: &str, item: Value);
    /// `del value[key]` of a mapping.
    fn delete(&mut self, key: &str);
    /// `value.append(item)` of a list.
    fn push(&mut self, item: Value);
    /// `list(value)` of a mapping with text keys.
    fn keys(&self) -> Vec<String>;
    /// `[item[key] for item in value]` of a list of mappings.
    fn column(&self, key: &str) -> Vec<Value>;
    /// The texts of a list of strings.
    fn texts(&self) -> Vec<String>;
    /// The item of a list of mappings whose `name` is the given one.
    fn named(&self, name: &str) -> &Value;
    /// `key in value` of a mapping.
    fn has(&self, key: &str) -> bool;
}

impl ValueExt for Value {
    fn at(&self, key: &str) -> &Value {
        self.get(key)
            .unwrap_or_else(|| panic!("no key {key:?} in {}", self.py_repr()))
    }

    fn at_mut(&mut self, key: &str) -> &mut Value {
        let shown = self.py_repr();
        self.as_map_mut()
            .and_then(|map| map.get_mut(key))
            .unwrap_or_else(|| panic!("no key {key:?} in {shown}"))
    }

    fn nth(&self, index: usize) -> &Value {
        self.list()
            .get(index)
            .unwrap_or_else(|| panic!("no item {index} in {}", self.py_repr()))
    }

    fn nth_mut(&mut self, index: usize) -> &mut Value {
        let shown = self.py_repr();
        self.as_list_mut()
            .and_then(|items| items.get_mut(index))
            .unwrap_or_else(|| panic!("no item {index} in {shown}"))
    }

    fn text(&self) -> &str {
        self.as_str().unwrap_or_else(|| panic!("{} is no text", self.py_repr()))
    }

    fn list(&self) -> &[Value] {
        self.as_list()
            .unwrap_or_else(|| panic!("{} is no list", self.py_repr()))
    }

    fn set(&mut self, key: &str, item: Value) {
        let shown = self.py_repr();
        self.as_map_mut()
            .unwrap_or_else(|| panic!("{shown} is no mapping"))
            .insert(key, item);
    }

    fn delete(&mut self, key: &str) {
        let shown = self.py_repr();
        self.as_map_mut()
            .and_then(|map| map.remove(key))
            .unwrap_or_else(|| panic!("no key {key:?} in {shown}"));
    }

    fn push(&mut self, item: Value) {
        let shown = self.py_repr();
        self.as_list_mut()
            .unwrap_or_else(|| panic!("{shown} is no list"))
            .push(item);
    }

    fn keys(&self) -> Vec<String> {
        self.as_map()
            .unwrap_or_else(|| panic!("{} is no mapping", self.py_repr()))
            .keys()
            .map(|key| key.text().to_string())
            .collect()
    }

    fn column(&self, key: &str) -> Vec<Value> {
        self.list().iter().map(|item| item.at(key).clone()).collect()
    }

    fn texts(&self) -> Vec<String> {
        self.list().iter().map(|item| item.text().to_string()).collect()
    }

    fn named(&self, name: &str) -> &Value {
        self.list()
            .iter()
            .find(|item| item.get_str("name") == Some(name))
            .unwrap_or_else(|| panic!("no item named {name:?} in {}", self.py_repr()))
    }

    fn has(&self, key: &str) -> bool {
        self.as_map()
            .unwrap_or_else(|| panic!("{} is no mapping", self.py_repr()))
            .contains_key(key)
    }
}

/// The children of an XML element with a tag, as `element.findall(tag)` gives them.
pub fn find_all<'a, 'input>(element: roxmltree::Node<'a, 'input>, tag: &str) -> Vec<roxmltree::Node<'a, 'input>> {
    element.children().filter(|child| child.has_tag_name(tag)).collect()
}

/// The element and everything below it with a tag, in document order, as `element.iter(tag)` gives them.
pub fn iter_all<'a, 'input>(element: roxmltree::Node<'a, 'input>, tag: &str) -> Vec<roxmltree::Node<'a, 'input>> {
    element.descendants().filter(|node| node.has_tag_name(tag)).collect()
}

/// An attribute of each element, None where it is not set.
pub fn attributes<'a>(elements: &[roxmltree::Node<'a, '_>], name: &str) -> Vec<Option<&'a str>> {
    elements.iter().map(|element| element.attribute(name)).collect()
}
