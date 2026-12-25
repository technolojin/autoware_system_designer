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

//! File operations of the generators, failing with the text Python's `OSError` has.

use std::fs;
use std::io;

use awsd_base::{ospath, pyfmt, Error, Result};

/// Text of the `OSError` of a failed operation on `path`: `[Errno 2] No such file or directory: '/x'`.
pub fn os_error_text(error: &io::Error, path: &str) -> String {
    let text = error.to_string();
    match error.raw_os_error() {
        Some(errno) => {
            let described = text.strip_suffix(&format!(" (os error {errno})")).unwrap_or(&text);
            format!("[Errno {errno}] {described}: {}", pyfmt::str_repr(path))
        }
        None => text,
    }
}

/// Name of the subclass of `OSError` Python raises for an error number.
fn os_error_class(error: &io::Error) -> &'static str {
    match error.raw_os_error() {
        Some(2) => "FileNotFoundError",
        Some(17) => "FileExistsError",
        Some(1 | 13) => "PermissionError",
        Some(21) => "IsADirectoryError",
        Some(20) => "NotADirectoryError",
        Some(4) => "InterruptedError",
        Some(110) => "TimeoutError",
        _ => "OSError",
    }
}

/// The unexpected error of a failed operation on `path`.
pub fn os_error(error: &io::Error, path: &str) -> Box<Error> {
    Error::unexpected_class(os_error_class(error), os_error_text(error, path))
}

/// The directory and every missing one above it; the error names the directory that could not be made.
fn make_directories(path: &str) -> std::result::Result<(), (io::Error, String)> {
    let (mut head, mut tail) = (ospath::dirname(path), ospath::basename(path));
    if tail.is_empty() {
        (head, tail) = (ospath::dirname(head), ospath::basename(head));
    }
    if !head.is_empty() && !tail.is_empty() && !ospath::exists(head) {
        match make_directories(head) {
            // Another process made the directory meanwhile.
            Err((error, _)) if error.kind() == io::ErrorKind::AlreadyExists => {}
            other => other?,
        }
        // `xxx/newdir/.` exists if `xxx/newdir` exists.
        if tail == "." {
            return Ok(());
        }
    }
    match fs::create_dir(path) {
        // The operating system may report an existing directory as another error than "exists".
        Err(_) if ospath::is_dir(path) => Ok(()),
        Err(error) => Err((error, path.to_string())),
        Ok(()) => Ok(()),
    }
}

/// `os.makedirs(path, exist_ok=True)`.
pub fn makedirs(path: &str) -> Result<()> {
    make_directories(path).map_err(|(error, failed)| os_error(&error, &failed))
}

/// `os.makedirs(os.path.dirname(path), exist_ok=True)`.
pub fn make_parent_dirs(path: &str) -> Result<()> {
    makedirs(ospath::dirname(path))
}

/// `open(path, "w").write(text)`: the file is made or emptied, then written.
pub fn write_text(path: &str, text: &str) -> Result<()> {
    fs::write(path, text).map_err(|error| os_error(&error, path))
}

/// `open(path).read()` of a UTF-8 file.
pub fn read_text(path: &str) -> Result<String> {
    let bytes = fs::read(path).map_err(|error| os_error(&error, path))?;
    String::from_utf8(bytes).map_err(|error| {
        let at = error.utf8_error().valid_up_to();
        let byte = error.as_bytes().get(at).copied().unwrap_or(0);
        Error::unexpected_class(
            "UnicodeDecodeError",
            format!("'utf-8' codec can't decode byte 0x{byte:02x} in position {at}: invalid start byte"),
        )
    })
}

/// `shutil.rmtree(path, ignore_errors=True)`.
pub fn rmtree_ignore_errors(path: &str) {
    // A link to a directory is refused, as `rmtree` refuses it.
    match fs::symlink_metadata(path) {
        Ok(found) if found.is_dir() => {
            let _ = fs::remove_dir_all(path);
        }
        _ => {}
    }
}

/// `shutil.rmtree(path)`.
pub fn rmtree(path: &str) -> Result<()> {
    let found = fs::symlink_metadata(path).map_err(|error| os_error(&error, path))?;
    if found.file_type().is_symlink() {
        return Err(Error::unexpected_class(
            "OSError",
            "Cannot call rmtree on a symbolic link",
        ));
    }
    fs::remove_dir_all(path).map_err(|error| os_error(&error, path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_read_as_python_prints_them() {
        let error = read_text("/no/such/file").unwrap_err();
        assert_eq!(error.message, "[Errno 2] No such file or directory: '/no/such/file'");
        assert_eq!(
            makedirs("").unwrap_err().message,
            "[Errno 2] No such file or directory: ''"
        );
    }

    #[test]
    fn a_missing_directory_is_made_with_the_ones_above_it() {
        let root = std::env::temp_dir().join(format!("awsd-files-{}", std::process::id()));
        let root = root.to_str().unwrap();
        makedirs(&format!("{root}/a/b/")).unwrap();
        makedirs(&format!("{root}/a/b")).unwrap();
        makedirs(&format!("{root}/a/c/.")).unwrap();
        assert!(ospath::is_dir(&format!("{root}/a/b")) && ospath::is_dir(&format!("{root}/a/c")));
        write_text(&format!("{root}/file"), "x").unwrap();
        // The error names the first directory that cannot be made, not the one asked for.
        assert_eq!(
            makedirs(&format!("{root}/file/d/e")).unwrap_err().message,
            format!("[Errno 20] Not a directory: '{root}/file/d'")
        );
        assert_eq!(
            makedirs(&format!("{root}/file")).unwrap_err().message,
            format!("[Errno 17] File exists: '{root}/file'")
        );
        rmtree(root).unwrap();
    }
}
