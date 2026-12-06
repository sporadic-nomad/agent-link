//! Synthetic Pi RPC peer: answers the adapter's commands with the made-up records in
//! `tests/fixtures/pi-rpc/records.json`, in the order that Pi 1.8.0's RPC mode writes them
//! (see the fixture's provenance). No model, configuration or credentials.
use serde_json::{Value, json};
use std::io::{BufRead, Write};

fn emit(value: &Value) {
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{value}").unwrap();
    stdout.flush().unwrap();
}

fn emit_all(records: &Value) {
    for record in records.as_array().unwrap() {
        emit(record);
    }
}

/// Plays `scene`. Every argument after the scene is Pi's: they are written to `pi-args.json`
/// in the working folder, and `--session` chooses the session that `get_state` reports.
pub(super) fn run(scene: &str) {
    assert!(std::env::var_os("ANTHROPIC_API_KEY").is_none());
    let fixture: Value =
        serde_json::from_str(include_str!("../../fixtures/pi-rpc/records.json")).unwrap();
    let args: Vec<String> = std::env::args().skip(3).collect();
    std::fs::write("pi-args.json", json!(args).to_string()).unwrap();
    let session = args
        .iter()
        .position(|arg| arg == "--session")
        .and_then(|i| args.get(i + 1));
    let state = &fixture["responses"]["get_state"]["data"];
    let (id, file) = match session {
        _ if scene == "wrong-session" => ("another-session".to_owned(), json!("/elsewhere.jsonl")),
        Some(path) if path.contains('/') || path.contains('\\') => {
            ("fixture-session".to_owned(), json!(path))
        }
        Some(id) => (id.clone(), json!("/fixture/sessions/resumed.jsonl")),
        None => (
            state["sessionId"].as_str().unwrap().to_owned(),
            state["sessionFile"].clone(),
        ),
    };
    let mut running = false;
    let mut replies = 0;
    for line in std::io::stdin().lock().lines() {
        let record: Value = serde_json::from_str(&line.unwrap()).unwrap();
        let respond = |name: &str| {
            let mut response = fixture["responses"][name].clone();
            response["id"] = record["id"].clone();
            emit(&response);
        };
        let start = || {
            respond("prompt_started");
            emit(&json!({"type":"agent_start"}));
            emit(
                &json!({"type":"message_start","message":{"role":"assistant","content":[],"stopReason":"pending"}}),
            );
        };
        let settle = |reason: &str, aborted: bool| {
            emit(
                &json!({"type":"message_end","message":{"role":"assistant","content":[],"stopReason":reason}}),
            );
            emit(&json!({"type":"agent_end","messages":[],"willRetry":false}));
            emit(&json!({"type":"agent_settled","aborted":aborted}));
        };
        match (record["type"].as_str().unwrap(), scene) {
            ("get_state", "parse-error") => emit(&fixture["responses"]["parse_error"]),
            ("get_state", "oversized") => emit(&json!({"type":"future","pad":"x".repeat(4096)})),
            ("get_state", _) => {
                let mut response = fixture["responses"]["get_state"].clone();
                response["id"] = record["id"].clone();
                response["data"]["sessionId"] = json!(id);
                response["data"]["sessionFile"] = file.clone();
                emit(&response);
            }
            ("prompt", "refuse") => respond("prompt_refused"),
            ("prompt", "handled") => respond("prompt_handled"),
            ("prompt", "eof-mid-run") => {
                start();
                return;
            }
            ("prompt", "abort") => {
                start();
                running = true;
            }
            ("prompt", "dialog") => {
                start();
                emit(&fixture["dialogs"]["select"]);
            }
            ("prompt", "large") => {
                start();
                let text = record["message"].as_str().unwrap();
                emit(
                    &json!({"type":"message_update","assistantMessageEvent":{"type":"text_end","contentIndex":0,"content":text}}),
                );
                settle("stop", false);
            }
            ("prompt", _) => {
                respond("prompt_started");
                emit_all(&fixture["run"]);
            }
            // Pi answers an abort once the run has settled.
            ("abort", _) => {
                if running {
                    settle("aborted", true);
                    running = false;
                }
                respond("abort");
            }
            // Pi sends nothing back for a reply. This peer shows what it got, as a record
            // type that Pi doesn't have.
            ("extension_ui_response", "dialog") => {
                emit(&json!({"type":"fixture_received","record":record}));
                replies += 1;
                if replies == 1 {
                    emit(&fixture["dialogs"]["editor"]);
                } else {
                    settle("stop", false);
                }
            }
            _ => panic!("unexpected input for this scene"),
        }
    }
}
