//! bzns-search: a full-text index behind a line protocol.
//!
//! One JSON object per line on the standard input, one answer per line on the standard
//! output, matched by `id`. The index is a cache of what its caller holds elsewhere: it can be
//! dropped and built again at any time.

mod found;
mod index;
mod query;

use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::index::Engine;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--version" || a == "version") {
        println!("bzns-search {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    let dir = match args.iter().position(|a| a == "--index") {
        Some(i) if i + 1 < args.len() => PathBuf::from(&args[i + 1]),
        _ => {
            eprintln!("usage: bzns-search --index <folder>");
            std::process::exit(2);
        }
    };

    let (engine, fresh) = match Engine::open(&dir) {
        Ok(opened) => opened,
        Err(e) => {
            eprintln!("bzns-search: cannot open the index in {}: {e}", dir.display());
            std::process::exit(1);
        }
    };
    let engine = Arc::new(engine);
    let out = Arc::new(Mutex::new(std::io::stdout()));
    answer(
        &out,
        json!({ "ready": true, "fresh": fresh, "schema": index::SCHEMA_VERSION, "version": env!("CARGO_PKG_VERSION") }),
    );

    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let request: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                answer(&out, json!({ "id": null, "error": "request.json", "detail": e.to_string() }));
                continue;
            }
        };
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let op = request.get("op").and_then(Value::as_str).unwrap_or("").to_string();
        // Queries run beside the writes, so a long batch never holds a search back.
        if op == "query" {
            let engine = engine.clone();
            let out = out.clone();
            std::thread::spawn(move || {
                let result = query::run(&engine, &request);
                reply(&out, id, result);
            });
            continue;
        }
        let result = match op.as_str() {
            "put" => engine.put(&request),
            "delete" => engine.delete(&request),
            "commit" => engine.commit(),
            "clear" => engine.clear(),
            "status" => engine.status(),
            _ => Err(format!("request.op: {op}")),
        };
        reply(&out, id, result);
    }
    // The caller closed the input: keep what was written.
    let _ = engine.commit();
}

fn reply(out: &Arc<Mutex<std::io::Stdout>>, id: Value, result: Result<Value, String>) {
    match result {
        Ok(mut value) => {
            value["id"] = id;
            answer(out, value);
        }
        Err(e) => answer(out, json!({ "id": id, "error": e })),
    }
}

fn answer(out: &Arc<Mutex<std::io::Stdout>>, value: Value) {
    let mut out = out.lock().unwrap();
    let _ = writeln!(out, "{value}");
    let _ = out.flush();
}
