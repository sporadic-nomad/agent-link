//! Synthetic pinned Claude stream-json peer; no SDK, config or credentials.
use serde_json::{Value, json};
use std::io::{BufRead, Write};
fn emit(value: Value) {
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{value}").unwrap();
    stdout.flush().unwrap();
}

/// Plays a resumed session, and writes the kind of each input to `claude-input`.
///
/// `after-input` follows the order recorded with Claude 2.1.332 and `--safe-mode`
/// (`docs/agent-launch-validation.md`): nothing has an ID until the first message, and
/// then the session state reports it first. Every value is made up.
fn resumed(scene: &str) {
    const ID: &str = "provider-session";
    let hook = |id: &str| json!({"type":"system","subtype":"hook_started","session_id":id});
    let mut log = std::fs::File::create("claude-input").unwrap();
    for line in std::io::stdin().lock().lines() {
        let value: Value = serde_json::from_str(&line.unwrap()).unwrap();
        let kind = value["request"]["subtype"]
            .as_str()
            .or(value["type"].as_str())
            .unwrap();
        writeln!(log, "{kind}").unwrap();
        if kind != "user" {
            emit(
                json!({"type":"control_response","response":{"subtype":"success","request_id":value["request_id"],"response":{}}}),
            );
            match (kind, scene) {
                ("initialize", "before-input") => emit(hook(ID)),
                ("initialize", "wrong-before-input") => emit(hook("other-session")),
                _ => {}
            }
            continue;
        }
        let id = match scene {
            "after-input" | "before-input" => ID,
            "wrong-after-input" => "other-session",
            // The turn ends, and only a later frame has the ID.
            "early-result" => {
                emit(json!({"type":"result","subtype":"success","is_error":false}));
                ID
            }
            "end-of-stream" => return,
            "no-id" => {
                emit(json!({"type":"system","subtype":"status"}));
                continue;
            }
            _ => panic!("unexpected scene"),
        };
        emit(
            json!({"type":"system","subtype":"session_state_changed","state":"running","session_id":id}),
        );
        emit(json!({"type":"system","subtype":"init","session_id":id}));
        emit(
            json!({"type":"assistant","session_id":id,"message":{"id":"reply","content":[{"type":"text","text":"synthetic reply"}]}}),
        );
        emit(json!({"type":"result","subtype":"success","is_error":false,"session_id":id}));
    }
}

pub(super) fn run(scene: &str) {
    assert!(std::env::var_os("CLAUDECODE").is_none());
    assert!(std::env::var_os("ANTHROPIC_API_KEY").is_none());
    if let Some(scene) = scene.strip_prefix("resume-") {
        return resumed(scene);
    }
    let fixtures: Value = serde_json::from_str(include_str!(
        "../../fixtures/claude-stream-json/events.json"
    ))
    .unwrap();
    if scene == "report-launch" {
        // Skips the program and the two words that select this scene.
        let report = json!({
            "args": std::env::args().skip(3).collect::<Vec<_>>(),
            "reads_session_state": std::env::var("CLAUDE_CODE_SDK_READS_SESSION_STATE").ok(),
        });
        std::fs::write("claude-launch.json", report.to_string()).unwrap();
    }
    for line in std::io::stdin().lock().lines() {
        let value: Value = serde_json::from_str(&line.unwrap()).unwrap();
        match value["type"].as_str() {
            Some("control_request") => {
                if value["request"]["subtype"] == "initialize" {
                    emit(fixtures["init"].clone());
                }
                emit(
                    json!({"type":"control_response","response":{"subtype":"success","request_id":value["request_id"],"response":{}}}),
                );
            }
            Some("user") => {
                if scene == "before-result-eof" {
                    return;
                }
                if scene == "silent" {
                    continue;
                }
                if scene == "large" {
                    let text = value["message"]["content"].as_str().unwrap();
                    assert_eq!(text.len(), 6 * 1024 * 1024);
                    emit(
                        json!({"type":"assistant","message":{"id":"large","content":[{"type":"text","text":text}]}}),
                    );
                    let mut approval = fixtures["approval"].clone();
                    approval["request"]["input"]["file_path"] = json!(text);
                    emit(approval);
                    continue;
                }
                let mut result = fixtures["result"].clone();
                result["user_message_uuids"][0] = value["uuid"].clone();
                if scene == "failed-result" {
                    result["subtype"] = json!("error_during_execution");
                    result["is_error"] = json!(true);
                } else if scene == "unknown-result" {
                    result["subtype"] = json!("future_result");
                }
                emit(result);
                if scene == "eof" {
                    return;
                }
                emit(
                    json!({"type":"system","subtype":"session_state_changed","state":"running","session_id":"provider-session"}),
                );
                emit(fixtures["approval"].clone());
            }
            Some("control_response") => emit(
                json!({"type":"system","subtype":"session_state_changed","state":"idle","session_id":"provider-session"}),
            ),
            _ => panic!("unexpected fixture input"),
        }
    }
}
