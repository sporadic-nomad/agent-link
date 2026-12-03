//! Credential-free stable-v1 wire peer. No real provider or filesystem operations.
use serde_json::{Value, json};
use std::io::{BufRead, Write};
fn emit(v: Value) {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{v}").unwrap();
    out.flush().unwrap();
}
fn response(request: &Value, result: Value) {
    emit(json!({"jsonrpc":"2.0","id":request["id"],"result":result}));
}
fn update(text: &str) {
    emit(
        json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":text},"future":true}}}),
    );
}
pub(super) fn run(scene: &str) {
    assert!(std::env::var_os("OPENAI_API_KEY").is_none());
    let fixture: Value =
        serde_json::from_str(include_str!("../../fixtures/acp/stable-v1.json")).unwrap();
    let mut prompt = None;
    let mut session = fixture["session"].clone();
    for line in std::io::stdin().lock().lines() {
        let request: Value = serde_json::from_str(&line.unwrap()).unwrap();
        match request["method"].as_str() {
            Some("initialize") => {
                assert_eq!(request["params"]["protocolVersion"], 1);
                assert_eq!(request["params"]["clientCapabilities"], json!({}));
                let mut initialized = fixture["initialize"].clone();
                if scene == "version" {
                    initialized["protocolVersion"] = json!(2);
                }
                if scene == "tools" {
                    initialized["agentCapabilities"]["mcpCapabilities"] = json!({"http":true});
                }
                response(&request, initialized);
            }
            Some("session/new") => {
                if scene == "tools" {
                    response(
                        &request,
                        json!({"sessionId":"s","receivedMcp":request["params"]["mcpServers"]}),
                    );
                } else if scene == "controls" {
                    response(&request, session.clone());
                } else {
                    response(&request, json!({"sessionId":"s"}));
                }
            }
            // OpenCode 2.4.2's recorded results: it rejects a made-up ID, and a resume
            // doesn't replay anything.
            Some("session/resume") if scene == "opencode-2.4.2" => {
                if request["params"]["sessionId"] == "s" {
                    response(&request, json!({}));
                } else {
                    emit(
                        json!({"jsonrpc":"2.0","id":request["id"],"error":{"code":-32602,"message":"synthetic: no such session"}}),
                    );
                }
            }
            Some("session/load" | "session/resume") => {
                assert_eq!(request["params"]["sessionId"], "s");
                update("history");
                response(&request, json!({"future":true}));
            }
            Some("session/set_mode") => {
                assert_eq!(request["params"], json!({"sessionId":"s","modeId":"code"}));
                response(&request, json!({}));
                // The agent can also switch modes itself.
                emit(
                    json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"current_mode_update","currentModeId":"ask"}}}),
                );
            }
            Some("session/set_config_option") => {
                let params = &request["params"];
                if params["value"] == "high" {
                    emit(
                        json!({"jsonrpc":"2.0","id":request["id"],"error":{"code":-32602,"message":"synthetic refusal"}}),
                    );
                    continue;
                }
                assert_eq!(
                    *params,
                    json!({"sessionId":"s","configId":"llm","value":"large"})
                );
                session["configOptions"][0]["currentValue"] = params["value"].clone();
                response(
                    &request,
                    json!({"configOptions":session["configOptions"],"future":true}),
                );
            }
            Some("session/prompt") => {
                assert_eq!(request["params"]["sessionId"], "s");
                if scene == "eof" {
                    return;
                }
                if scene == "silent" {
                    continue;
                }
                if scene == "remote-error" {
                    emit(
                        json!({"jsonrpc":"2.0","id":request["id"],"error":{"code":-32603,"message":"synthetic failure"}}),
                    );
                    continue;
                }
                if scene == "opencode-2.4.2" {
                    // A subagent's own updates and requests have the main session's ID and
                    // a mark, and its options come in the recorded order.
                    let mark =
                        json!({"opencode/child-session":{"id":"c","parentID":"s","depth":1}});
                    emit(
                        json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"child"},"_meta":mark}}}),
                    );
                    prompt = Some(request);
                    emit(
                        json!({"jsonrpc":"2.0","id":18,"method":"session/request_permission","params":{"sessionId":"s","toolCall":{"toolCallId":"c:a","kind":"read","_meta":mark},"options":[{"optionId":"o1","name":"Allow once","kind":"allow_once"},{"optionId":"o2","name":"Always allow","kind":"allow_always"},{"optionId":"o3","name":"Reject","kind":"reject_once"}]}}),
                    );
                    continue;
                }
                update("hello");
                if scene == "permission" || scene == "cancel" {
                    prompt = Some(request);
                    emit(
                        json!({"jsonrpc":"2.0","id":17,"method":"session/request_permission","params":{"sessionId":"s","toolCall":{"toolCallId":"tool","title":"Read"},"options":[{"optionId":"yes","name":"Allow","kind":"allow_once"},{"optionId":"no","name":"Reject","kind":"reject_once"}]}}),
                    );
                } else {
                    emit(
                        json!({"jsonrpc":"2.0","id":91,"method":"fs/read_text_file","params":{"sessionId":"s","path":"unused"}}),
                    );
                    response(&request, json!({"stopReason":"end_turn","future":true}));
                    update("late");
                }
            }
            Some("session/cancel") => {}
            None if request["id"] == 17 => {
                let outcome = &request["result"]["outcome"];
                if scene == "cancel" {
                    assert_eq!(outcome["outcome"], "cancelled");
                } else {
                    assert_eq!(outcome["optionId"], "no");
                }
                response(
                    &prompt.take().unwrap(),
                    json!({"stopReason":if scene=="cancel"{"cancelled"}else{"end_turn"}}),
                );
            }
            None if request["id"] == 18 => {
                assert_eq!(request["result"]["outcome"]["optionId"], "o2");
                update("done");
                response(&prompt.take().unwrap(), json!({"stopReason":"end_turn"}));
            }
            None if request["id"] == 91 => {
                assert_eq!(request["error"]["code"], -32601);
            }
            _ => panic!("unexpected synthetic request"),
        }
    }
}
