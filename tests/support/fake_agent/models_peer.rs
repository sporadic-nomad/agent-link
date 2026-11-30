//! Plays each agent's model lookup. It makes up every name, and **fails on any input that a
//! lookup shouldn't send**, such as a user message or a thread.
//!
//! The arguments choose the agent, and [`SCENE`] chooses what happens. Every scene also
//! prints made-up secrets where a real CLI could print account details. The names of all
//! input go to `input` in the report folder.
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

pub(super) const SCENE: &str = "AGENT_LINK_TEST_MODELS";
/// The file that a list command prints.
const OUTPUT: &str = "AGENT_LINK_TEST_OUTPUT";
const REPORT: &str = "AGENT_LINK_TEST_REPORT";

/// The same text as in `tests/common/models.rs`.
const SECRETS: &str = "person@example.com example-max-plan s3cret";

pub(super) fn run(scene: &str) {
    eprintln!("note: {SECRETS}");
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|arg| arg == "app-server") {
        each_input(|request| codex(scene, request));
    } else if args.iter().any(|arg| arg == "--input-format") {
        each_input(|request| claude(scene, request));
    } else {
        let text = std::fs::read(std::env::var_os(OUTPUT).expect("a file to print")).unwrap();
        std::io::stdout().write_all(&text).unwrap();
    }
}

fn report_folder() -> PathBuf {
    std::env::var_os(REPORT).expect("a report folder").into()
}

fn append(path: &Path, line: &str) {
    let mut options = std::fs::OpenOptions::new();
    let mut file = options.create(true).append(true).open(path).unwrap();
    writeln!(file, "{line}").unwrap();
}

/// Records each input before `answer` can end the process.
fn each_input(mut answer: impl FnMut(&Value)) {
    let input = report_folder().join("input");
    for line in std::io::stdin().lock().lines() {
        let value: Value = serde_json::from_str(&line.unwrap()).unwrap();
        let name = match (&value["method"], &value["params"]) {
            (Value::String(method), params) if method == "model/list" => {
                format!("{method} {} {}", params["cursor"], params["limit"])
            }
            (Value::String(method), _) => method.clone(),
            _ => format!("{} {}", value["type"], value["request"]["subtype"]).replace('"', ""),
        };
        append(&input, &name);
        answer(&value);
    }
}

fn print(text: &[u8]) {
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(text).unwrap();
    stdout.write_all(b"\n").unwrap();
    stdout.flush().unwrap();
}

fn emit(value: &Value) {
    print(value.to_string().as_bytes());
}

/// Scenes that don't depend on the agent. Returns whether this was one.
fn shared(scene: &str) -> bool {
    match scene {
        "eof" => std::process::exit(0),
        "crash" => std::process::exit(3),
        "not-json" => print(SECRETS.as_bytes()),
        "utf8" => print(b"{\"type\":\"\xff\"}"),
        // Never answers, and starts a process of its own.
        "silent" => {
            let sleep = std::process::Command::new("/bin/sleep").arg("300").spawn();
            append(
                &report_folder().join("started"),
                &sleep.unwrap().id().to_string(),
            );
        }
        // More than 1 MiB in one line, and then in several shorter ones.
        "long-line" => emit(&json!({"type": "system", "method": "x", "text": text(1 << 20)})),
        "long-output" => {
            for _ in 0..5 {
                emit(&json!({"type": "system", "method": "x", "text": text(1 << 18)}));
            }
        }
        _ => return false,
    }
    true
}

fn text(len: usize) -> String {
    "x".repeat(len)
}

/// `count` is over 8 KiB of output for 100 models, and well under 1 MiB for 1,001.
fn count(scene: &str) -> usize {
    match scene {
        "large" => 100,
        "most" => 1000,
        "too-many" => 1001,
        _ => panic!("unknown scene {scene}"),
    }
}

fn claude(scene: &str, request: &Value) {
    assert_eq!(request["type"], "control_request", "only initialize");
    assert_eq!(
        request["request"]["subtype"], "initialize",
        "only initialize"
    );
    if shared(scene) {
        return;
    }
    // More than the adapter keeps by default, and nothing reads them.
    for _ in 0..200 {
        emit(&json!({"type": "system", "subtype": "fixture", "text": SECRETS}));
    }
    let model = |i: usize| json!({"value": format!("made-up-model-{i}"), "displayName": text(80)});
    let mut answer: Value = serde_json::from_str(include_str!(
        "../../fixtures/model-lookup/claude-2.1.332.json"
    ))
    .unwrap();
    answer["response"]["request_id"] = request["request_id"].clone();
    let response = &mut answer["response"]["response"];
    response["account"] = json!({"email": SECRETS});
    match scene {
        "sample" => {}
        "empty" => response["models"] = json!([]),
        "malformed" => response["models"][1]["value"] = json!({"text": SECRETS}),
        "refused" => {
            answer["response"] = json!({
                "subtype": "error", "request_id": request["request_id"], "error": SECRETS,
            });
        }
        _ => response["models"] = (0..count(scene)).map(model).collect(),
    }
    emit(&answer);
}

fn codex(scene: &str, request: &Value) {
    let id = &request["id"];
    match request["method"].as_str() {
        Some("initialize") if scene == "refused-start" => {
            return emit(&json!({"id": id, "error": {"code": -1, "message": SECRETS}}));
        }
        Some("initialize") => {
            return emit(&json!({"id": id, "result": {"userAgent": "fixture", "x": SECRETS}}));
        }
        // More than the adapter keeps by default, and nothing reads them.
        Some("initialized") => {
            for _ in 0..200 {
                emit(&json!({"method": "fixture/notice", "params": {"text": SECRETS}}));
            }
            return;
        }
        Some("model/list") => {}
        other => panic!("only initialize and model/list, not {other:?}"),
    }
    if shared(scene) {
        return;
    }
    let cursor = request["params"]["cursor"].as_str();
    let model = |i: usize| json!({"model": format!("made-up-model-{i}"), "displayName": text(80)});
    // `made-up-cursor-N` asks for page N, and no cursor for page 0.
    let page = cursor.map_or(0, |cursor| {
        let number = cursor.strip_prefix("made-up-cursor-").unwrap();
        number.parse::<usize>().unwrap()
    });
    let next = |page: usize| json!(format!("made-up-cursor-{page}"));
    let result = match scene {
        "sample" => {
            let pages: Value = serde_json::from_str(include_str!(
                "../../fixtures/model-lookup/codex-0.172.0.json"
            ))
            .unwrap();
            pages[page].clone()
        }
        "refused" => {
            return emit(&json!({"id": id, "error": {"code": -1, "message": SECRETS}}));
        }
        "empty" => json!({"data": [], "nextCursor": null}),
        "malformed" => json!({"data": [{"model": [SECRETS]}], "nextCursor": null}),
        // Page 1 gives its own cursor again.
        "repeated" => json!({"data": [model(page)], "nextCursor": next(1)}),
        // Pages 1, 2 and 3, and then 1 again.
        "loop" => json!({"data": [model(page)], "nextCursor": next(page % 3 + 1)}),
        // All 20 pages together take 10 seconds.
        "slow-pages" => {
            std::thread::sleep(std::time::Duration::from_millis(500));
            json!({"data": [model(page)], "nextCursor": next(page + 1)})
        }
        "20-pages" if page == 19 => json!({"data": [model(page)], "nextCursor": null}),
        "20-pages" | "endless" => json!({"data": [model(page)], "nextCursor": next(page + 1)}),
        // Every page is under 1 MiB, but together they're not.
        "long-pages" => {
            let mut long = model(page);
            long["description"] = json!(text(1 << 18));
            json!({"data": [long], "nextCursor": next(page + 1)})
        }
        _ => {
            let limit = request["params"]["limit"].as_u64().unwrap() as usize;
            let (start, all) = (page * limit, count(scene));
            let end = (start + limit).min(all);
            let next = if end < all {
                next(page + 1)
            } else {
                Value::Null
            };
            json!({"data": (start..end).map(model).collect::<Vec<_>>(), "nextCursor": next})
        }
    };
    emit(&json!({"id": id, "result": result}));
}
