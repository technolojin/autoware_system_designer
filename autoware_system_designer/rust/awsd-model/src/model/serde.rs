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

//! Record serialization: the `Dump` implementation of a record is its export schema.
//!
//! A record writes its fields in the order it declares them, the fields of the record it extends first, then
//! its derived values (such as `unique_id`). What a field declaration states is written out in the `dump` of
//! its record:
//!
//! - working state is never exported;
//! - a field exported only when its value differs from the field default, or only when it is set;
//! - the exported key name when it differs from the field name;
//! - a reference to another record exported as the `unique_id` of that record (or a list of them).
//!
//! An enum member is exported as its name in lower case.

use std::path::{Path, PathBuf};

use awsd_base::{ospath, Map, Value};

/// A record, or a value of one, with a JSON form.
pub trait Dump {
    /// JSON-compatible data of the record.
    fn dump(&self) -> Value;
}

/// Serialize a record (or container of records) to JSON-compatible data.
pub fn dump<T: Dump + ?Sized>(obj: &T) -> Value {
    obj.dump()
}

impl Dump for Value {
    fn dump(&self) -> Value {
        self.clone()
    }
}

impl Dump for Map {
    fn dump(&self) -> Value {
        Value::Map(self.clone())
    }
}

impl Dump for bool {
    fn dump(&self) -> Value {
        Value::Bool(*self)
    }
}

impl Dump for i64 {
    fn dump(&self) -> Value {
        Value::Int(*self)
    }
}

impl Dump for f64 {
    fn dump(&self) -> Value {
        Value::Float(*self)
    }
}

impl Dump for str {
    fn dump(&self) -> Value {
        Value::Str(self.to_string())
    }
}

impl Dump for String {
    fn dump(&self) -> Value {
        Value::Str(self.clone())
    }
}

impl Dump for Path {
    /// A path is exported as its text.
    fn dump(&self) -> Value {
        Value::Str(ospath::pathlib_str(&self.to_string_lossy()))
    }
}

impl Dump for PathBuf {
    fn dump(&self) -> Value {
        self.as_path().dump()
    }
}

impl<T: Dump> Dump for Option<T> {
    fn dump(&self) -> Value {
        self.as_ref().map_or(Value::Null, Dump::dump)
    }
}

impl<T: Dump> Dump for [T] {
    fn dump(&self) -> Value {
        Value::List(self.iter().map(Dump::dump).collect())
    }
}

impl<T: Dump> Dump for Vec<T> {
    fn dump(&self) -> Value {
        self.as_slice().dump()
    }
}

impl<T: Dump + ?Sized> Dump for &T {
    fn dump(&self) -> Value {
        (**self).dump()
    }
}

/// Name of an enum member as it is exported: in lower case.
pub fn dump_enum_name(name: &str) -> Value {
    Value::Str(name.to_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;
    use awsd_base::{vlist, vmap};

    #[test]
    fn plain_values_dump_as_themselves() {
        assert_eq!(dump(&Some("a".to_string())), Value::from("a"));
        assert_eq!(dump(&None::<String>), Value::Null);
        assert_eq!(dump(&vec![1i64, 2]), vlist![1i64, 2i64]);
        assert_eq!(dump(Path::new("/ws//a/./b.yaml")), Value::from("/ws/a/b.yaml"));
        assert_eq!(dump(&vmap! {"k" => 1.5f64}), vmap! {"k" => 1.5f64});
        assert_eq!(dump_enum_name("DEFAULT_FILE"), Value::from("default_file"));
    }
}
