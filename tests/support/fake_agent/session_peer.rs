//! Plays the four native protocols for the session facade's tests. Credential-free;
//! every value is made up.
//!
//! The arguments of each built-in profile's launch choose the protocol (`app-server` for
//! Codex, `acp` for ACP, `--input-format` for Claude, `--mode rpc` for Pi), [`SCENE`]
//! chooses the handshake, and each message's text chooses its turn. Each protocol sends
//! reply text in its own shape: Codex as an agent message item (`item/started`, deltas,
//! then `item/completed` with the whole text), ACP as message chunks, Claude as one whole
//! `assistant` message per content block, and Pi as each text block's `text_delta`s and
//! then its `text_end` with the whole text, inside an assistant message. With
//! `--include-partial-messages` in the launch, Claude streams each message first:
//! `message_start`, then each block's start, deltas and stop followed by that block's whole
//! message, as its transcripts lay out one message's blocks. Pi's records follow the
//! adapter's fixtures (`tests/fixtures/pi-rpc/`): the `prompt` response, then the run from
//! `agent_start` to `agent_settled`.
//!
//! | Text | Turn |
//! |---|---|
//! | `hello` | reply `hi` (Codex, Pi and Claude's partial deltas in two pieces), then the turn completes |
//! | `successor` | Codex completes this turn and reports a different active turn on the same thread |
//! | `quick` | as `hello`, but Codex ends the turn before its `turn/start` response |
//! | `approve` | one approval request; the reply says `allowed`, `denied` or `widened`. Pi, which has no approvals: one confirm dialog; the reply says `allowed`, `denied` or `cancelled` |
//! | `narrow` | as `approve`, but no one-time allow is offered, nor ACP's one-time reject |
//! | `reject` | Codex, ACP and Pi refuse the turn with an error; Claude ends it with an error result |
//! | `wait` | text `working`, then the turn waits for an interrupt |
//! | `slowstop` | Pi: as `wait`, but after the first abort it says ` stopping` and settles only after a second one |
//! | `exit` | text `bye`, then the process exits mid-turn |
//! | `hang` | nothing more |
//! | `flood` | [`FLOOD`] texts, then the turn completes |
//! | `subagent` | Codex: a child thread's turn reuses the root turn's ID and item ID, then the root says `root` |
//! | `snapshot` | Codex: `hi` as a delta and then as its item's snapshot, then an item `whole` with only a snapshot |
//! | `story` | reply items `Hello` and `World`, in pieces, with a tool call between them |
//! | `blocks` | Claude and Pi: one message with two text blocks, `Hello` and `World`; the others as `story` |
//! | `rewrite` | Codex, Pi and Claude's partial deltas say `draft`, then the item's whole text is `final`; ACP and Claude's whole messages say only `final` |
//! | `many` | [`MANY`] reply items, `0 ` to `64 `, one more than the facade tracks; then Codex repeats item `0 `'s snapshot |
//! | `dialog` | Pi: a select, a confirm, an input and an editor dialog, each awaited in turn; then the reply lists the answers, separated by spaces (`cancelled` for a cancellation) |
//! | `ask` | Pi: as `approve`, but an input handler asks the confirm dialog before Pi answers the prompt, which it does only once the dialog is resolved |
//! | `retry` | Pi: a failed attempt, `agent_end` with `willRetry`, then a retry in the same run that says `Recovered.`, then `agent_settled` |
//! | `handled`, `queued`, `unknown` | Pi: the prompt's response says `handled`, `queued` or no disposition, and no run follows |
//! | `failed` | Pi: an extension command whose handler threw: an `extension_error` for `command`, then a `handled` response, as Pi 1.8.0 answers it |
//! | `background` | Pi: a `handled` prompt whose extension command starts a run of its own. Until an abort settles that run, Pi refuses every prompt |
//! | `hold` | Pi: a `handled` prompt that Pi answers only once [`RELEASE`] exists |
//! | `midfail` | ACP: text `partial`, then an error response to the prompt |
//! | `switch` | Pi: a `handled` prompt whose extension command switched sessions, so every later `get_state` names another one |
//! | `switchquiet` | Pi: as `switch`, but the prompt's response has no disposition |
//! | `switchtext` | Pi: as `switch`, but the other session writes the text `other` before Pi answers the prompt, and `more` after it |
//! | `chatty` | Pi: a `handled` prompt whose extension command writes the text `aside` in the same session before Pi answers the prompt |
//! | `foreign` | Claude: three results that aren't the message's (one names another message in its list, one names another alone, one has an empty list), then the text `own` and a result that lists the message beside another |
//! | `unnamed` | Claude: the text `old`, then a result that names no message, as older Claude versions write it |
//! | `abandon` | Claude: asks for an approval and ends the turn without waiting for the answer |
//!
//! Like Claude, the peer names each user message's `uuid` in the result of its turn
//! (`user_message_uuid` and `user_message_uuids`), unless the turn says otherwise.
//!
//! Scenes: `session` (ordinary), `hang` (never answers `initialize`, or Pi's `get_state`),
//! `active` (a resumed Codex turn is waiting for an interrupt),
//! `load` (ACP offers only `session/load`, which replays two `history` updates),
//! `norestore` (ACP offers neither restore) and `early` (Codex sends a `child` thread's
//! text before it answers `thread/start` or `thread/resume`, which it does only once
//! [`RELEASE`] exists). Known sessions: Codex `t`, ACP `s`, Claude
//! `provider-session`, Pi `pi-session`; others are refused, and Claude and Pi exit at once.
//! Like Pi, the peer opens its session for a `--session` that the ID only starts with. In
//! its working folder the peer writes its PID to `peer.pid`, its arguments to `peer-args`
//! and the name of each input it reads to `session-input`.
use std::io::{BufRead, Write};

use serde_json::{Value, json};

pub(super) const SCENE: &str = "AGENT_LINK_TEST_SESSION";

const CLAUDE_ID: &str = "provider-session";

const PI_ID: &str = "pi-session";

/// The file in the working folder whose creation lets a held answer go.
const RELEASE: &str = "release";

/// Waits until the test has created [`RELEASE`].
fn released() {
    while !std::path::Path::new(RELEASE).exists() {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// How many reply items `many` sends: one more than the facade tracks.
const MANY: usize = 65;

/// How many texts `flood` sends: more than any adapter's default event budget (Pi's 256).
const FLOOD: usize = 300;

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
    } else if args.starts_with(&["--mode".into(), "rpc".into()]) {
        pi(scene, &args);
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
            "thread/start" | "thread/resume" if scene == "early" => {
                // Another thread's text, before this response says which thread is the root.
                emit(
                    &json!({"method": "item/agentMessage/delta", "params": {"threadId": "child",
                    "turnId": "child-turn", "itemId": "m", "delta": "early"}}),
                );
                released();
                respond(&request, json!({"thread": {"id": "t", "turns": []}}));
            }
            "thread/start" => respond(&request, json!({"thread": {"id": "t", "turns": []}})),
            "thread/resume" if scene == "active" && request["params"]["threadId"] == "t" => {
                respond(
                    &request,
                    json!({"thread": {"id": "t", "turns": [
                        {"id": "resumed", "status": "inProgress", "items": []}
                    ]}}),
                );
                let interrupt = input.until(|v| v["method"] == "turn/interrupt");
                assert_eq!(interrupt["params"]["turnId"], "resumed");
                respond(&interrupt, json!({}));
                emit(
                    &json!({"method": "turn/completed", "params": {"threadId": "t",
                    "turn": {"id": "resumed", "status": "interrupted", "items": []}}}),
                );
            }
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
        "successor" => {
            thread("t", "turn/completed", "completed");
            return emit(
                &json!({"method": "turn/started", "params": {"threadId": "t",
                "turn": {"id": "other", "status": "inProgress", "items": []}}}),
            );
        }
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
        "flood" => (0..FLOOD).for_each(|_| delta("t", "m", "x")),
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
        "midfail" => {
            acp_update("partial");
            return refuse(request);
        }
        // The agent's own request with the prompt's method and ID: the two directions
        // number their requests separately. The client answers it with an error.
        "mirror" => {
            emit(
                &json!({"jsonrpc": "2.0", "id": request["id"], "method": "session/prompt",
                "params": {}}),
            );
            input.until(|v| v["id"] == request["id"] && v.get("error").is_some());
            acp_update("hi");
        }
        // An update after the turn's end, which belongs to no prompt.
        "trail" => {
            acp_update("hi");
            respond(request, json!({"stopReason": stop}));
            return emit(
                &json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "s",
                "update": {"sessionUpdate": "config_option_update", "configOptions": []}}}),
            );
        }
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
        "flood" => (0..FLOOD).for_each(|_| acp_update("x")),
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
        uuid: Value::Null,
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
                claude.uuid = message["uuid"].clone();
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

/// A result with `names` as its fields beside the usual ones.
fn claude_result(subtype: &str, names: Value) {
    let mut result = json!({"type": "result", "subtype": subtype,
        "is_error": subtype != "success", "session_id": CLAUDE_ID});
    let fields = names.as_object().cloned().unwrap_or_default();
    result.as_object_mut().unwrap().extend(fields);
    emit(&result);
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
    /// The `uuid` of the user message whose turn this is, if it has one.
    uuid: Value,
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

    /// The turn's own result, which names its user message as Claude does.
    fn result(&self, subtype: &str) {
        let names = match &self.uuid {
            Value::Null => Value::Null,
            uuid => json!({"user_message_uuid": uuid, "user_message_uuids": [uuid]}),
        };
        claude_result(subtype, names);
    }

    fn turn(&mut self, text: &str) {
        match text {
            "hello" | "quick" => self.message(&[Block::Text(&["h", "i"])]),
            "reject" => return self.result("error_during_execution"),
            // A second result after the turn's own, as for a background task that ends
            // while the session is idle. It answers no message.
            "late" => {
                self.text("first");
                self.result("success");
                return claude_result("success", json!({"uuid": "late"}));
            }
            // Results of turns that were under way when Claude read the message: another
            // message's, and an interrupted turn's that put its message back. Then the
            // message's own turn, which a later message joined.
            "foreign" => {
                let uuid = self.uuid.as_str().expect("a message UUID").to_owned();
                let parts: Vec<&str> = uuid.split('-').collect();
                let lengths: Vec<usize> = parts.iter().map(|part| part.len()).collect();
                assert_eq!(lengths, [8, 4, 4, 4, 12], "a UUID");
                assert!(parts[2].starts_with('4'), "version 4");
                let mut others: Vec<_> = (0..65).map(|i| format!("other-{i}")).collect();
                claude_result(
                    "success",
                    json!({"user_message_uuid": "other", "user_message_uuids": others}),
                );
                claude_result("success", json!({"user_message_uuid": "other"}));
                claude_result("error_during_execution", json!({"user_message_uuids": []}));
                self.text("own");
                others.push(uuid.to_uppercase());
                return claude_result(
                    "success",
                    json!({"user_message_uuid": "later",
                        "user_message_uuids": others}),
                );
            }
            "unnamed" => {
                self.text("old");
                return claude_result("success", Value::Null);
            }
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
            "abandon" => {
                emit(
                    &json!({"type": "control_request", "request_id": "perm-abandoned",
                    "request": {"subtype": "can_use_tool", "tool_name": "Write",
                    "input": {"file_path": "synthetic"}}}),
                );
            }
            "wait" => {
                self.text("working");
                let interrupt = self.input.until(|v| v["request"]["subtype"] == "interrupt");
                claude_success(&interrupt);
                return self.result("error_during_execution");
            }
            "exit" => {
                self.text("bye");
                std::process::exit(0);
            }
            "hang" => return,
            "flood" => (0..FLOOD).for_each(|_| self.text("x")),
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
        self.result("success");
    }
}

fn pi(scene: &str, args: &[String]) {
    let session = args
        .iter()
        .position(|arg| arg == "--session")
        .and_then(|i| args.get(i + 1));
    // As Pi does: the session whose ID starts with the one given, and an exit for none.
    if session.is_some_and(|id| !PI_ID.starts_with(id.as_str())) {
        std::process::exit(1);
    }
    let mut pi = Pi {
        input: Input::new(),
        switched: false,
        extension_run: false,
    };
    loop {
        let record = pi.input.next();
        match record["type"].as_str() {
            Some("get_state") if scene == "hang" => {}
            Some("get_state") => pi_response(
                &record,
                json!({"sessionId": if pi.switched { "pi-session-other" } else { PI_ID },
                    "sessionFile": "/fixture/sessions/pi-session.jsonl",
                    "isStreaming": false, "messageCount": 0}),
            ),
            Some("prompt") => {
                let text = record["message"].as_str().unwrap().to_owned();
                pi.turn(&record, &text);
            }
            // An abort stops whichever run is active, an extension's included.
            Some("abort") if pi.extension_run => {
                pi.extension_run = false;
                pi.settle(true);
                pi_response(&record, Value::Null);
            }
            // Idle: Pi answers an abort at once.
            Some("abort") => pi_response(&record, Value::Null),
            _ => {}
        }
    }
}

/// A successful response to `request`, with `data` unless it's null.
fn pi_response(request: &Value, data: Value) {
    let mut response = json!({"type": "response", "id": request["id"],
        "command": request["type"], "success": true});
    if !data.is_null() {
        response["data"] = data;
    }
    emit(&response);
}

fn pi_update(event: Value) {
    emit(&json!({"type": "message_update", "assistantMessageEvent": event}));
}

fn pi_message_start() {
    emit(
        &json!({"type": "message_start", "message": {"role": "assistant", "content": [],
        "stopReason": "pending"}}),
    );
}

fn pi_message_end(stop: &str) {
    emit(
        &json!({"type": "message_end", "message": {"role": "assistant", "content": [],
        "stopReason": stop}}),
    );
}

/// One content block of a Pi assistant message.
enum PiBlock<'a> {
    /// Text, in the pieces of its `text_delta`s; its `text_end` has the whole text.
    Text(&'a [&'a str]),
    /// A text block whose `text_end` contradicts its delta.
    Rewritten(&'a str, &'a str),
    /// A `bash` tool call.
    Tool,
}

struct Pi {
    input: Input,
    /// An extension command has switched to another session.
    switched: bool,
    /// A run that an extension started, not a prompt, is active.
    extension_run: bool,
}

impl Pi {
    /// One assistant message, whose stop reason Pi's outcome rule reads at the run's end.
    fn message(&self, blocks: &[PiBlock<'_>], stop: &str) {
        pi_message_start();
        for (index, block) in blocks.iter().enumerate() {
            match block {
                PiBlock::Text(parts) => {
                    pi_update(json!({"type": "text_start", "contentIndex": index}));
                    for part in *parts {
                        pi_update(json!({"type": "text_delta", "contentIndex": index,
                            "delta": part}));
                    }
                    pi_update(json!({"type": "text_end", "contentIndex": index,
                        "content": parts.concat()}));
                }
                PiBlock::Rewritten(draft, last) => {
                    pi_update(json!({"type": "text_start", "contentIndex": index}));
                    pi_update(json!({"type": "text_delta", "contentIndex": index,
                        "delta": draft}));
                    pi_update(json!({"type": "text_end", "contentIndex": index,
                        "content": last}));
                }
                PiBlock::Tool => {
                    pi_update(json!({"type": "toolcall_start", "contentIndex": index}));
                    pi_update(json!({"type": "toolcall_end", "contentIndex": index,
                        "toolCall": {"type": "toolCall", "id": "call", "name": "bash",
                        "arguments": {"command": "true"}}}));
                }
            }
        }
        pi_message_end(stop);
    }

    fn text(&self, text: &str) {
        self.message(&[PiBlock::Text(&[text])], "stop");
    }

    /// The run's end: `agent_end`, then `agent_settled`.
    fn settle(&self, aborted: bool) {
        emit(&json!({"type": "agent_end", "messages": [], "willRetry": false}));
        emit(&json!({"type": "agent_settled", "aborted": aborted}));
    }

    /// One extension dialog, awaited: its answer, as the reply lists it.
    fn dialog(&mut self, request: Value) -> String {
        let id = request["id"].clone();
        emit(&request);
        let reply = self
            .input
            .until(|v| v["type"] == "extension_ui_response" && v["id"] == id);
        if reply["cancelled"] == true {
            "cancelled".into()
        } else if let Some(confirmed) = reply["confirmed"].as_bool() {
            confirmed.to_string()
        } else {
            reply["value"].as_str().unwrap_or("none").to_owned()
        }
    }

    fn turn(&mut self, request: &Value, text: &str) {
        // As Pi refuses a prompt without a streaming behavior while a run is active.
        let text = if self.extension_run { "reject" } else { text };
        match text {
            "reject" => {
                return emit(&json!({"type": "response", "id": request["id"],
                    "command": "prompt", "success": false, "error": "synthetic refusal"}));
            }
            "handled" | "queued" => {
                return pi_response(request, json!({"disposition": text}));
            }
            "failed" => {
                // Pi reports the handler's error, then answers the prompt as handled.
                emit(
                    &json!({"type": "extension_error", "extensionPath": "command:synthetic",
                    "event": "command", "error": "synthetic"}),
                );
                return pi_response(request, json!({"disposition": "handled"}));
            }
            "background" => {
                self.extension_run = true;
                pi_response(request, json!({"disposition": "handled"}));
                return emit(&json!({"type": "agent_start"}));
            }
            "hold" => {
                released();
                return pi_response(request, json!({"disposition": "handled"}));
            }
            "switch" => {
                self.switched = true;
                return pi_response(request, json!({"disposition": "handled"}));
            }
            "switchquiet" => {
                self.switched = true;
                return pi_response(request, json!({}));
            }
            // The command switches sessions, and the other session writes before and
            // after the command returns.
            "switchtext" => {
                self.switched = true;
                self.text("other");
                pi_response(request, json!({"disposition": "handled"}));
                return self.text("more");
            }
            // The command writes in the session that it leaves as it is.
            "chatty" => {
                self.text("aside");
                return pi_response(request, json!({"disposition": "handled"}));
            }
            "unknown" => return pi_response(request, json!({})),
            "ask" => {
                // An input handler asks first: Pi answers the prompt only after that.
                let answer = self.dialog(json!({"type": "extension_ui_request",
                    "id": "confirm-1", "method": "confirm", "title": "Send it?",
                    "message": "synthetic"}));
                pi_response(request, json!({"disposition": "started"}));
                emit(&json!({"type": "agent_start"}));
                self.text(match answer.as_str() {
                    "true" => "allowed",
                    "false" => "denied",
                    _ => "cancelled",
                });
                return self.settle(false);
            }
            _ => {
                pi_response(request, json!({"disposition": "started"}));
                emit(&json!({"type": "agent_start"}));
            }
        }
        match text {
            "hello" | "quick" => self.message(&[PiBlock::Text(&["h", "i"])], "stop"),
            "approve" | "narrow" => {
                let answer = self.dialog(json!({"type": "extension_ui_request",
                    "id": "confirm-1", "method": "confirm", "title": "Allow the write?",
                    "message": "synthetic"}));
                self.text(match answer.as_str() {
                    "true" => "allowed",
                    "false" => "denied",
                    _ => "cancelled",
                });
            }
            "wait" | "slowstop" => {
                pi_message_start();
                pi_update(json!({"type": "text_start", "contentIndex": 0}));
                pi_update(json!({"type": "text_delta", "contentIndex": 0, "delta": "working"}));
                let mut aborts = vec![self.input.until(|v| v["type"] == "abort")];
                if text == "slowstop" {
                    // Still stopping: the run settles only after another abort.
                    pi_update(json!({"type": "text_delta", "contentIndex": 0,
                        "delta": " stopping"}));
                    aborts.push(self.input.until(|v| v["type"] == "abort"));
                }
                pi_message_end("aborted");
                self.settle(true);
                // Pi answers an abort only once the run has settled.
                return aborts
                    .iter()
                    .for_each(|abort| pi_response(abort, Value::Null));
            }
            "exit" => {
                pi_message_start();
                pi_update(json!({"type": "text_delta", "contentIndex": 0, "delta": "bye"}));
                std::process::exit(0);
            }
            "hang" => return,
            "flood" => {
                pi_message_start();
                for _ in 0..FLOOD {
                    pi_update(json!({"type": "text_delta", "contentIndex": 0, "delta": "x"}));
                }
                pi_message_end("stop");
            }
            "story" => {
                self.message(&[PiBlock::Text(&["Hel", "lo"]), PiBlock::Tool], "toolUse");
                for kind in ["tool_execution_start", "tool_execution_end"] {
                    emit(
                        &json!({"type": kind, "toolCallId": "call", "toolName": "bash",
                        "args": {"command": "true"}}),
                    );
                }
                self.message(&[PiBlock::Text(&["Wor", "ld"])], "stop");
            }
            // A final tool whose result says `terminate`: Pi skips the follow-up
            // response, so the run's last assistant message stops for the tool call.
            "terminate" => {
                self.message(&[PiBlock::Text(&["Done"]), PiBlock::Tool], "toolUse");
                for kind in ["tool_execution_start", "tool_execution_end"] {
                    emit(
                        &json!({"type": kind, "toolCallId": "call", "toolName": "bash",
                        "args": {"command": "true"}}),
                    );
                }
            }
            "blocks" => self.message(
                &[PiBlock::Text(&["Hel", "lo"]), PiBlock::Text(&["Wor", "ld"])],
                "stop",
            ),
            "rewrite" => self.message(&[PiBlock::Rewritten("draft", "final")], "stop"),
            "many" => (0..MANY).for_each(|i| self.text(&format!("{i} "))),
            "dialog" => {
                let answers = [
                    json!({"type": "extension_ui_request", "id": "select-1",
                        "method": "select", "title": "Pick one", "options": ["First", "Second"],
                        "timeout": 60000}),
                    json!({"type": "extension_ui_request", "id": "confirm-1",
                        "method": "confirm", "title": "Go on?", "message": "synthetic"}),
                    json!({"type": "extension_ui_request", "id": "input-1",
                        "method": "input", "title": "Name", "placeholder": "synthetic"}),
                    json!({"type": "extension_ui_request", "id": "editor-1",
                        "method": "editor", "title": "Notes", "prefill": "line one"}),
                ]
                .map(|request| self.dialog(request));
                self.text(&answers.join(" "));
            }
            "retry" => {
                // A failed attempt that Pi retries within the same run.
                self.message(&[], "error");
                emit(&json!({"type": "agent_end", "messages": [], "willRetry": true}));
                emit(
                    &json!({"type": "auto_retry_start", "attempt": 1, "maxAttempts": 3,
                    "delayMs": 1, "errorMessage": "synthetic overload"}),
                );
                emit(&json!({"type": "agent_start"}));
                self.text("Recovered.");
                emit(&json!({"type": "auto_retry_end", "success": true, "attempt": 1}));
            }
            _ => panic!("unknown turn"),
        }
        self.settle(false);
    }
}
