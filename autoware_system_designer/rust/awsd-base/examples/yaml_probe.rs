//! Differential test helper: what `awsd_base::yaml` makes of documents, for a driver that asks PyYAML the same.
//!
//! `yaml_probe <mode>` reads requests from stdin and writes one framed answer per request to stdout. A request
//! is a line `<path>` (for the load modes) or `<options> <path>` (for dump); an answer is a line
//! `<status> <byte length>` followed by that many bytes and a newline. The status is `ok` or `error`.
//!
//! Modes: `load-safe`, `load-design` (repr of the value), `source-design` (source map as sorted lines
//! `pointer<TAB>line<TAB>column`), `dump` (the options are `sort,flow,width`, each document is loaded with the
//! safe flavor and dumped), `dump-item` (as `dump` for `[item]` of each item of a top-level list).

use std::io::{BufRead, Write};

use awsd_base::yaml::{dump, load, load_with_source, DumpOptions, Flavor};
use awsd_base::Value;

fn options(text: &str) -> DumpOptions {
    let parts: Vec<&str> = text.split(',').collect();
    DumpOptions {
        sort_keys: parts[0] == "1",
        default_flow_style: parts[1] == "1",
        width: parts[2].parse().expect("width"),
    }
}

fn answer(mode: &str, request: &str) -> Result<String, String> {
    let (head, path) = match mode {
        "dump" | "dump-item" => request.split_once(' ').ok_or("missing options")?,
        _ => ("", request),
    };
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    match mode {
        "load-safe" => load(&text, Flavor::Safe).map(|v| v.py_repr()).map_err(|e| e.message),
        "load-design" => load(&text, Flavor::Design).map(|v| v.py_repr()).map_err(|e| e.message),
        "source-design" => {
            let (_, map) = load_with_source(&text, Flavor::Design).map_err(|e| e.message)?;
            let mut lines: Vec<String> = map
                .iter()
                .map(|(k, m)| format!("{k}\t{}\t{}", m.line, m.column))
                .collect();
            lines.sort();
            Ok(lines.join("\n"))
        }
        "dump" => {
            let value = load(&text, Flavor::Safe).map_err(|e| e.message)?;
            Ok(dump(&value, &options(head)))
        }
        "dump-item" => {
            let value = load(&text, Flavor::Safe).map_err(|e| e.message)?;
            let items = value.as_list().ok_or("no list")?;
            let options = options(head);
            Ok(items
                .iter()
                .map(|item| dump(&Value::List(vec![item.clone()]), &options))
                .collect::<Vec<_>>()
                .join("\u{0}"))
        }
        other => Err(format!("unknown mode {other}")),
    }
}

fn main() {
    let mode = std::env::args().nth(1).expect("mode");
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = std::io::BufWriter::new(stdout.lock());
    for line in stdin.lock().lines() {
        let line = line.expect("request");
        let (status, body) = match answer(&mode, &line) {
            Ok(body) => ("ok", body),
            Err(body) => ("error", body),
        };
        writeln!(out, "{status} {}", body.len()).expect("write");
        out.write_all(body.as_bytes()).expect("write");
        out.write_all(b"\n").expect("write");
    }
}
