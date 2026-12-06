//! Plays the three native protocols for the session facade's tests. Credential-free;
//! every value is made up.
//!
//! The arguments of each built-in profile's launch choose the protocol (`app-server` for
//! Codex, `acp` for ACP, `--input-format` for Claude), [`SCENE`] chooses the handshake,
//! and each message's text chooses its turn. Each protocol sends reply text in its own
//! shape: Codex as an agent message item (`item/started`, deltas, then `item/completed`
//! with the whole text), ACP as message chunks, and Claude as one whole `assistant`
//! message per content block. With `--include-partial-messages` in the launch, Claude
//! streams each message first: `message_start`, then each block's start, deltas and stop
//! followed by that block's whole message, as its transcripts lay out one message's blocks.
//!
//! | Text | Turn |
//! |---|---|
//! | `hello` | reply `hi` (Codex and Claude's partial deltas in two pieces), then the turn completes |
//! | `quick` | as `hello`, but Codex ends the turn before its `turn/start` response |
//! | `approve` | one approval request; the reply says `allowed`, `denied` or `widened` |
//! | `narrow` | as `approve`, but no one-time allow is offered, nor ACP's one-time reject |
//! | `reject` | Codex and ACP refuse the turn with an error; Claude ends it with an error result |
//! | `wait` | text `working`, then the turn waits for an interrupt |
//! | `exit` | text `bye`, then the process exits mid-turn |
//! | `hang` | nothing more |
//! | `flood` | 200 texts, then the turn completes |
//! | `subagent` | Codex: a child thread's turn reuses the root turn's ID and item ID, then the root says `root` |
//! | `snapshot` | Codex: `hi` as a delta and then as its item's snapshot, then an item `whole` with only a snapshot |
//! | `story` | reply items `Hello` and `World`, in pieces, with a tool call between them |
//! | `blocks` | Claude: one message with two text blocks, `Hello` and `World`; the others as `story` |
//! | `rewrite` | Codex and Claude's partial deltas say `draft`, then the item's whole text is `final`; ACP and Claude's whole messages say only `final` |
//! | `many` | [`MANY`] reply items, `0 ` to `64 `, one more than the facade tracks; then Codex repeats item `0 `'s snapshot |
//!
//! Scenes: `session` (ordinary), `hang` (never answers `initialize`), `load` (ACP offers
//! only `session/load`, which replays two `history` updates) and `norestore` (ACP offers
//! neither restore). Known sessions: Codex `t`, ACP `s`, Claude `provider-session`; others
//! are refused, and Claude exits at once. In its working folder the peer writes its PID
//! to `peer.pid`, its arguments to `peer-args` and the name of each input it reads to
//! `session-input`.
use std::io::{BufRead, Write};

use serde_json::{Value, json};

pub(super) const SCENE: &str = "AGENT_LINK_TEST_SESSION";

const CLAUDE_ID: &str = "provider-session";

/// How many reply items `many` sends: one more than the facade tracks.
const MANY: usize = 65;

pub(super) fn run(scene: &str) {
    std::fs::write("peer.pid", std::process::id().to_string()).unwrap();
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::fs::write("peer-args", args.join("\n")).unwrap();
    if args.first().is_some_and(|arg| arg == "app-server") {
        codex(scene);
    } else if args.iter().any(|arg| arg == "--input-format") {
        claude(scene, &args);
    } else if args.first().is_some_and(|arg| arg == "acp") {
        acp(scene);
    } else {
        panic!("no protocol in the arguments");
    }
}

fn emit(value: &Value) {
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{value}").unwrap();
    stdout.flush().unwrap();
}

struct Input {
    lines: std::io::Lines<std::io::StdinLock<'static>>,
    log: std::fs::File,
}

impl Input {
    fn new() -> Self {
        Self {
            lines: std::io::stdin().lock().lines(),
            log: std::fs::File::create("session-input").unwrap(),
        }
    }

    /// The next message, after recording its name. Ends the process at EOF.
    fn next(&mut self) -> Value {
        let Some(line) = self.lines.next() else {
            std::process::exit(0)
        };
        let value: Value = serde_json::from_str(&line.unwrap()).unwrap();
        let name = value["method"]
            .as_str()
            .or(value["request"]["subtype"].as_str())
            .or(value["type"].as_str())
            .unwrap_or("reply");
        writeln!(self.log, "{name}").unwrap();
        value
    }

    /// The first message that `wanted` accepts; others are only recorded.
    fn until(&mut self, wanted: impl Fn(&Value) -> bool) -> Value {
        loop {
            let value = self.next();
            if wanted(&value) {
                return value;
            }
        }
    }
}

fn respond(request: &Value, result: Value) {
    emit(&json!({"jsonrpc": "2.0", "id": request["id"], "result": result}));
}

fn refuse(request: &Value) {
    emit(&json!({"jsonrpc": "2.0", "id": request["id"],
        "error": {"code": -32602, "message": "synthetic refusal"}}));
}

fn codex(scene: &str) {
    let mut input = Input::new();
    let mut turns = 0;
    loop {
        let request = input.next();
        match request["method"].as_str().unwrap_or_default() {
            "initialize" if scene == "hang" => {}
            "initialize" => respond(&request, json!({"userAgent": "session-peer/0"})),
            "thread/start" => respond(&request, json!({"thread": {"id": "t", "turns": []}})),
            "thread/resume" if request["params"]["threadId"] == "t" => {
                respond(&request, json!({"thread": {"id": "t", "turns": []}}));
            }
            "thread/resume" => refuse(&request),
            "turn/start" => {
                turns += 1;
                let text = request["params"]["input"][0]["text"].as_str().unwrap();
                codex_turn(&mut input, &request, &format!("turn-{turns}"), text);
            }
            _ => {}
        }
    }
}

fn codex_turn(input: &mut Input, request: &Value, id: &str, text: &str) {
    let thread = |thread: &str, method: &str, status: &str| {
        emit(&json!({"method": method, "params": {"threadId": thread,
            "turn": {"id": id, "status": status, "items": []}}}));
    };
    let item = |thread: &str, method: &str, item: &str, text: &str| {
        emit(
            &json!({"method": method, "params": {"threadId": thread, "turnId": id,
            "item": {"id": item, "type": "agentMessage", "text": text}}}),
        );
    };
    let delta = |thread: &str, item: &str, text: &str| {
        emit(
            &json!({"method": "item/agentMessage/delta", "params": {"threadId": thread,
            "turnId": id, "itemId": item, "delta": text}}),
        );
    };
    // An agent message as Codex streams it: started empty, deltas, then completed whole.
    let message = |thread: &str, message: &str, parts: &[&str]| {
        item(thread, "item/started", message, "");
        parts.iter().for_each(|part| delta(thread, message, part));
        item(thread, "item/completed", message, &parts.concat());
    };
    let accept = || {
        respond(
            request,
            json!({"turn": {"id": id, "status": "inProgress", "items": []}}),
        )
    };
    match text {
        "reject" => return refuse(request),
        "quick" => {
            thread("t", "turn/started", "inProgress");
            message("t", "m", &["hi"]);
            thread("t", "turn/completed", "completed");
            return accept();
        }
        _ => {
            accept();
            thread("t", "turn/started", "inProgress");
        }
    }
    match text {
        "hello" => message("t", "m", &["h", "i"]),
        "approve" | "narrow" => {
            let offered = if text == "approve" {
                json!(["accept", "acceptForSession", "decline", "cancel"])
            } else {
                json!(["acceptForSession", "cancel"])
            };
            emit(
                &json!({"id": "ap", "method": "item/commandExecution/requestApproval",
                "params": {"threadId": "t", "turnId": id, "itemId": "c", "command": "synthetic",
                "availableDecisions": offered}}),
            );
            let reply = input.until(|v| v["id"] == "ap" && v.get("method").is_none());
            let word = match reply["result"]["decision"].as_str() {
                Some("accept") => "allowed",
                Some("decline" | "cancel") => "denied",
                _ => "widened",
            };
            message("t", "m", &[word]);
        }
        "wait" => {
            item("t", "item/started", "m", "");
            delta("t", "m", "working");
            let interrupt = input.until(|v| v["method"] == "turn/interrupt");
            respond(&interrupt, json!({}));
            return thread("t", "turn/completed", "interrupted");
        }
        "exit" => {
            item("t", "item/started", "m", "");
            delta("t", "m", "bye");
            std::process::exit(0);
        }
        "hang" => return,
        "flood" => (0..200).for_each(|_| delta("t", "m", "x")),
        "subagent" => {
            emit(&json!({"method": "thread/started", "params": {"thread": {"id": "child"}}}));
            thread("child", "turn/started", "inProgress");
            message("child", "m", &["child"]);
            thread("child", "turn/completed", "completed");
            message("t", "m", &["root"]);
        }
        "snapshot" => {
            delta("t", "m", "hi");
            item("t", "item/completed", "m", "hi");
            item("t", "item/completed", "n", "whole");
        }
        "story" | "blocks" => {
            message("t", "m1", &["Hel", "lo"]);
            for method in ["item/started", "item/completed"] {
                emit(
                    &json!({"method": method, "params": {"threadId": "t", "turnId": id,
                    "item": {"id": "c", "type": "commandExecution", "command": "synthetic"}}}),
                );
            }
            message("t", "m2", &["Wor", "ld"]);
        }
        "rewrite" => {
            item("t", "item/started", "m", "");
            delta("t", "m", "draft");
            item("t", "item/completed", "m", "final");
        }
        "many" => {
            for i in 0..MANY {
                message("t", &format!("m{i}"), &[&format!("{i} ")]);
            }
            item("t", "item/completed", "m0", "0 ");
        }
        _ => panic!("unknown turn"),
    }
    thread("t", "turn/completed", "completed");
}

fn acp(scene: &str) {
    let capabilities = match scene {
        "load" => json!({"loadSession": true}),
        "norestore" => json!({"loadSession": false}),
        _ => json!({"loadSession": true, "sessionCapabilities": {"resume": {}}}),
    };
    let mut input = Input::new();
    loop {
        let request = input.next();
        let known = request["params"]["sessionId"] == "s";
        match request["method"].as_str().unwrap_or_default() {
            "initialize" if scene == "hang" => {}
            "initialize" => respond(
                &request,
                json!({"protocolVersion": 1, "agentCapabilities": capabilities,
                    "agentInfo": {"name": "session-peer", "version": "0"}}),
            ),
            "session/new" => respond(&request, json!({"sessionId": "s"})),
            "session/resume" if known => respond(&request, json!({})),
            "session/load" if known => {
                acp_update("history 1");
                acp_update("history 2");
                respond(&request, json!({}));
            }
            "session/resume" | "session/load" => refuse(&request),
            "session/prompt" => {
                let text = request["params"]["prompt"][0]["text"].as_str().unwrap();
                acp_turn(&mut input, &request, text);
            }
            _ => {}
        }
    }
}

fn acp_update(text: &str) {
    emit(
        &json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "s",
        "update": {"sessionUpdate": "agent_message_chunk",
        "content": {"type": "text", "text": text}}}}),
    );
}

/// A tool call between message chunks, as ACP reports one.
fn acp_tool(id: &str) {
    emit(
        &json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "s",
        "update": {"sessionUpdate": "tool_call", "toolCallId": id, "title": "Read",
        "kind": "read", "status": "completed"}}}),
    );
}

fn acp_turn(input: &mut Input, request: &Value, text: &str) {
    let mut stop = "end_turn";
    match text {
        "hello" | "quick" => acp_update("hi"),
        "reject" => return refuse(request),
        "approve" | "narrow" => {
            let mut options = vec![
                json!({"optionId": "always", "name": "Always allow", "kind": "allow_always"}),
                json!({"optionId": "never", "name": "Never", "kind": "reject_always"}),
            ];
            if text == "approve" {
                options.insert(
                    1,
                    json!({"optionId": "once", "name": "Allow", "kind": "allow_once"}),
                );
                options.push(json!({"optionId": "no", "name": "Reject", "kind": "reject_once"}));
            }
            emit(
                &json!({"jsonrpc": "2.0", "id": 7, "method": "session/request_permission",
                "params": {"sessionId": "s", "toolCall": {"toolCallId": "c", "title": "Write"},
                "options": options}}),
            );
            let reply = input.until(|v| v["id"] == 7 && v.get("method").is_none());
            let outcome = &reply["result"]["outcome"];
            acp_update(
                match (outcome["outcome"].as_str(), outcome["optionId"].as_str()) {
                    (Some("selected"), Some("once")) => "allowed",
                    (Some("selected"), Some("no")) | (Some("cancelled"), None) => "denied",
                    _ => "widened",
                },
            );
        }
        "wait" => {
            acp_update("working");
            input.until(|v| v["method"] == "session/cancel");
            stop = "cancelled";
        }
        "exit" => {
            acp_update("bye");
            std::process::exit(0);
        }
        "hang" => return,
        "flood" => (0..200).for_each(|_| acp_update("x")),
        "story" | "blocks" => {
            acp_update("Hel");
            acp_update("lo");
            acp_tool("c");
            acp_update("Wor");
            acp_update("ld");
        }
        "rewrite" => acp_update("final"),
        "many" => {
            for i in 0..MANY {
                acp_update(&format!("{i} "));
                acp_tool(&format!("c{i}"));
            }
        }
        _ => panic!("unknown turn"),
    }
    respond(request, json!({"stopReason": stop}));
}

fn claude(scene: &str, args: &[String]) {
    let resume = args.iter().find_map(|arg| arg.strip_prefix("--resume="));
    if resume.is_some_and(|id| id != CLAUDE_ID) {
        // As Claude does for a session it doesn't have.
        std::process::exit(1);
    }
    let mut claude = Claude {
        input: Input::new(),
        partial: args.iter().any(|arg| arg == "--include-partial-messages"),
        messages: 0,
    };
    let mut reported = false;
    loop {
        let message = claude.input.next();
        match message["type"].as_str() {
            Some("control_request") if scene == "hang" => {}
            Some("control_request") => claude_success(&message),
            Some("user") => {
                // Claude reports its session with the first turn.
                if !reported {
                    emit(&json!({"type": "system", "subtype": "init", "session_id": CLAUDE_ID}));
                    reported = true;
                }
                let text = message["message"]["content"].as_str().unwrap();
                claude.turn(text);
            }
            _ => {}
        }
    }
}

fn claude_success(request: &Value) {
    emit(
        &json!({"type": "control_response", "response": {"subtype": "success",
        "request_id": request["request_id"], "response": {}}}),
    );
}

fn claude_result(subtype: &str) {
    emit(
        &json!({"type": "result", "subtype": subtype, "is_error": subtype != "success",
        "session_id": CLAUDE_ID}),
    );
}

/// One content block of a Claude message.
enum Block<'a> {
    /// Text, in the pieces that partial messages stream.
    Text(&'a [&'a str]),
    /// A tool call, which a tool result answers.
    Tool,
}

struct Claude {
    input: Input,
    /// The launch asks for partial messages.
    partial: bool,
    messages: usize,
}

impl Claude {
    /// A partial message's stream event, if the launch asks for them.
    fn stream(&self, event: Value) {
        if self.partial {
            emit(&json!({"type": "stream_event", "session_id": CLAUDE_ID,
                "parent_tool_use_id": null, "uuid": "stream", "event": event}));
        }
    }

    /// One assistant message, each block whole after its own partial deltas.
    fn message(&mut self, blocks: &[Block<'_>]) {
        self.messages += 1;
        let id = format!("msg-{}", self.messages);
        self.stream(json!({"type": "message_start", "message": {"id": id,
            "type": "message", "role": "assistant", "content": []}}));
        for (index, block) in blocks.iter().enumerate() {
            let whole = match block {
                Block::Text(parts) => {
                    self.stream(json!({"type": "content_block_start", "index": index,
                        "content_block": {"type": "text", "text": ""}}));
                    for part in *parts {
                        self.stream(json!({"type": "content_block_delta", "index": index,
                            "delta": {"type": "text_delta", "text": part}}));
                    }
                    json!({"type": "text", "text": parts.concat()})
                }
                Block::Tool => {
                    self.stream(json!({"type": "content_block_start", "index": index,
                        "content_block": {"type": "tool_use", "id": "tool", "name": "Read",
                        "input": {}}}));
                    self.stream(json!({"type": "content_block_delta", "index": index,
                        "delta": {"type": "input_json_delta", "partial_json": "{}"}}));
                    json!({"type": "tool_use", "id": "tool", "name": "Read", "input": {}})
                }
            };
            self.stream(json!({"type": "content_block_stop", "index": index}));
            emit(&json!({"type": "assistant", "session_id": CLAUDE_ID,
                "parent_tool_use_id": null,
                "message": {"id": id, "role": "assistant", "content": [whole]}}));
        }
        self.stream(json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}}));
        self.stream(json!({"type": "message_stop"}));
    }

    fn text(&mut self, text: &str) {
        self.message(&[Block::Text(&[text])]);
    }

    fn turn(&mut self, text: &str) {
        match text {
            "hello" | "quick" => self.message(&[Block::Text(&["h", "i"])]),
            "reject" => return claude_result("error_during_execution"),
            "approve" | "narrow" => {
                // Without an input object, there's nothing to allow.
                let tool_input = if text == "approve" {
                    json!({"file_path": "synthetic"})
                } else {
                    Value::Null
                };
                emit(&json!({"type": "control_request", "request_id": "perm-1",
                    "request": {"subtype": "can_use_tool", "tool_name": "Write",
                    "input": tool_input}}));
                let reply = self.input.until(|v| {
                    v["type"] == "control_response" && v["response"]["request_id"] == "perm-1"
                });
                let answer = &reply["response"]["response"];
                let synthetic = answer["updatedInput"] == json!({"file_path": "synthetic"});
                self.text(match answer["behavior"].as_str() {
                    Some("allow") if synthetic => "allowed",
                    Some("deny") => "denied",
                    _ => "widened",
                });
            }
            "wait" => {
                self.text("working");
                let interrupt = self.input.until(|v| v["request"]["subtype"] == "interrupt");
                claude_success(&interrupt);
                return claude_result("error_during_execution");
            }
            "exit" => {
                self.text("bye");
                std::process::exit(0);
            }
            "hang" => return,
            "flood" => (0..200).for_each(|_| self.text("x")),
            "story" => {
                self.message(&[Block::Text(&["Hel", "lo"]), Block::Tool]);
                emit(
                    &json!({"type": "user", "session_id": CLAUDE_ID, "uuid": "tool-result",
                    "message": {"role": "user", "content": [{"type": "tool_result",
                    "tool_use_id": "tool", "content": "synthetic"}]}}),
                );
                self.message(&[Block::Text(&["Wor", "ld"])]);
            }
            "blocks" => {
                self.message(&[Block::Text(&["Hel", "lo"]), Block::Text(&["Wor", "ld"])]);
            }
            // Deltas that the whole block contradicts.
            "rewrite" if self.partial => {
                self.stream(
                    json!({"type": "message_start", "message": {"id": "msg-draft",
                    "type": "message", "role": "assistant", "content": []}}),
                );
                self.stream(json!({"type": "content_block_delta", "index": 0,
                    "delta": {"type": "text_delta", "text": "draft"}}));
                emit(&json!({"type": "assistant", "session_id": CLAUDE_ID,
                    "message": {"id": "msg-draft", "role": "assistant",
                    "content": [{"type": "text", "text": "final"}]}}));
            }
            "rewrite" => self.text("final"),
            "many" => (0..MANY).for_each(|i| self.text(&format!("{i} "))),
            _ => panic!("unknown turn"),
        }
        claude_result("success");
    }
}
