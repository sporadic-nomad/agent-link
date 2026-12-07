use super::*;

impl AcpClient {
    /// Starts an [`RpcSpawnSpec`](crate::rpc::RpcSpawnSpec), or an [`RpcSpawn`] with a
    /// final environment step.
    ///
    /// Validates budgets before spawning, forces strict UTF-8 and finite framing,
    /// and reserves two transport slots for ordinary/control writes. No handshake
    /// is sent until [`Self::initialize`]. Other transport settings are preserved.
    pub fn spawn(
        spawn: impl Into<RpcSpawn>,
        limits: AcpLimits,
    ) -> crate::Result<(Self, AcpEvents)> {
        Self::spawn_with_options(
            spawn,
            AcpOptions {
                limits,
                ..AcpOptions::default()
            },
        )
    }
    /// Spawns with explicit native-envelope retention. Omission does not remove
    /// permission metadata, native request outcomes or latest prompt evidence.
    pub fn spawn_with_options(
        spawn: impl Into<RpcSpawn>,
        options: AcpOptions,
    ) -> crate::Result<(Self, AcpEvents)> {
        Self::start(spawn.into(), options)
    }
    fn start(mut spawn: RpcSpawn, options: AcpOptions) -> crate::Result<(Self, AcpEvents)> {
        let spec = &mut spawn.spec;
        let limits = options.limits;
        validate_limits(limits)?;
        #[cfg(feature = "tools")]
        let mcp_servers = {
            if let Some(tools) = &spec.launch.tools {
                tools.require_backend(crate::tools::McpBackend::Acp)?;
            }
            spec.launch
                .tools
                .as_ref()
                .and_then(crate::tools::ToolAttachment::acp_servers)
                .cloned()
                .unwrap_or_else(|| json!([]))
        };
        spec.stdout_utf8 = RpcUtf8Mode::Strict;
        spec.limits.max_stdout_line_bytes = spec
            .limits
            .max_stdout_line_bytes
            .min(limits.max_frame_bytes);
        spec.limits.max_stdin_line_bytes = limits.max_frame_bytes;
        spec.limits.max_pending_stdin_lines = 2;
        spec.limits.max_pending_stdin_bytes = limits.max_frame_bytes * 2;
        let (child, incoming) = RpcChild::spawn(spawn)?;
        let (wake, wakes) = bounded(1);
        let shared = Arc::new(Shared {
            generation: child.id(),
            limits,
            native_events: options.native_events,
            state: Mutex::new(State::default()),
            events: Queue::new(limits.events, limits.event_bytes),
            wake,
            #[cfg(feature = "tools")]
            mcp_servers,
        });
        let worker = Arc::clone(&shared);
        std::thread::Builder::new()
            .name(format!("agent-link-acp-{}", child.id()))
            .spawn(move || run(worker, child, incoming, wakes))
            .map_err(|e| Error::Spawn(format!("spawn ACP dispatcher: {e}")))?;
        Ok((
            Self {
                shared: Arc::clone(&shared),
            },
            AcpEvents(Arc::clone(&shared.events)),
        ))
    }
    /// Process-local transport generation, never a native resume token.
    pub fn generation(&self) -> SessionId {
        self.shared.generation
    }
    /// Current state, including provisional restore identity and sticky failure.
    pub fn snapshot(&self) -> Snapshot {
        lock(&self.shared.state).snapshot.clone()
    }
    /// Sticky termination reason, readable even when the event queue is full.
    pub fn failure(&self) -> Option<Failure> {
        self.snapshot().failure
    }
    /// Settles tickets before returning; child kill/reap occurs on the dispatcher.
    pub fn close(&self) {
        self.shared.stop(Failure::Closed);
    }
    /// Negotiates exactly protocol version 1 and advertises no delegated filesystem
    /// or terminal handlers. Application identity is explicit; authentication is not
    /// automated. Incompatible versions terminate the connection.
    pub fn initialize(
        &self,
        name: &str,
        version: &str,
        deadline: Instant,
    ) -> Result<RequestTicket, AcpError> {
        self.check_text(name)?;
        self.check_text(version)?;
        self.request(Action::Initialize, "initialize", json!({"protocolVersion":1,"clientCapabilities":{},"clientInfo":{"name":name,"version":version}}), deadline, deadline)
    }
    /// Creates one native session. `cwd` is an absolute provider working directory;
    /// MCP connections prepared by the optional tools facade are supplied for this
    /// session; HTTP requires the agent's advertised capability. Native errors never
    /// trigger fallback. Without attachments the MCP list remains empty.
    pub fn session_new(&self, cwd: &str, deadline: Instant) -> Result<RequestTicket, AcpError> {
        self.check_text(cwd)?;
        self.request(
            Action::New,
            "session/new",
            json!({"cwd":cwd,"mcpServers":self.mcp_servers()}),
            deadline,
            deadline,
        )
    }
    /// Strictly loads exactly `session_id`, including replay before its response.
    /// Requires advertised `loadSession`; never creates a replacement session.
    pub fn session_load(
        &self,
        session_id: &str,
        cwd: &str,
        deadline: Instant,
    ) -> Result<RequestTicket, AcpError> {
        self.restore("session/load", session_id, cwd, deadline)
    }
    /// Strictly resumes exactly `session_id` without requesting replay. Requires
    /// `sessionCapabilities.resume`; never falls back to load or new.
    pub fn session_resume(
        &self,
        session_id: &str,
        cwd: &str,
        deadline: Instant,
    ) -> Result<RequestTicket, AcpError> {
        self.restore("session/resume", session_id, cwd, deadline)
    }
    fn restore(
        &self,
        method: &str,
        id: &str,
        cwd: &str,
        deadline: Instant,
    ) -> Result<RequestTicket, AcpError> {
        self.check_text(id)?;
        self.check_text(cwd)?;
        if id.is_empty() {
            return Err(AcpError::InvalidState);
        }
        self.request(
            Action::Restore {
                id: id.into(),
                method: if method == "session/load" {
                    "session/load"
                } else {
                    "session/resume"
                },
            },
            method,
            json!({"sessionId":id,"cwd":cwd,"mcpServers":self.mcp_servers()}),
            deadline,
            deadline,
        )
    }
    /// Sets the session's mode with `session/set_mode`. `mode_id` must be one of
    /// [`Snapshot::modes`]. **A mode can change which actions need permission.** ACP is
    /// replacing modes with config options, so if
    /// [`Snapshot::config_option`] finds one for `mode`, set that instead.
    ///
    /// This also works during a prompt. Until the agent answers, a new prompt or another
    /// change returns [`AcpError::Busy`], so a new turn can't start with the old setting.
    /// If the agent returns an error, the snapshot doesn't change. As with any request, a
    /// missed `deadline` ends the connection.
    ///
    /// # Errors
    ///
    /// Nothing is sent for [`AcpError::NotOffered`], [`AcpError::Busy`], or
    /// [`AcpError::InvalidState`] if there's no session.
    pub fn session_set_mode(
        &self,
        mode_id: &str,
        deadline: Instant,
    ) -> Result<RequestTicket, AcpError> {
        self.check_text(mode_id)?;
        self.request(
            Action::SetMode(mode_id.into()),
            "session/set_mode",
            json!({"modeId":mode_id}),
            deadline,
            deadline,
        )
    }
    /// Sets a config option, such as the model or reasoning effort, with
    /// `session/set_config_option`. `config_id` must be the `id` of a `select` option in
    /// [`Snapshot::config_options`], and `value` one of its choices. Boolean options aren't
    /// supported, and [`initialize`](Self::initialize) doesn't advertise them.
    ///
    /// The agent answers with its whole list, which replaces the one in the snapshot.
    /// **Changing one option can change others**, such as the efforts that a model offers,
    /// so read the snapshot again before the next change. If the answer has no valid list,
    /// the ticket still gets the response, but [`Snapshot::config_options`] becomes `None`.
    ///
    /// The rules for prompts, errors and deadlines are the same as for
    /// [`session_set_mode`](Self::session_set_mode).
    pub fn session_set_config_option(
        &self,
        config_id: &str,
        value: &str,
        deadline: Instant,
    ) -> Result<RequestTicket, AcpError> {
        self.check_text(config_id)?;
        self.check_text(value)?;
        self.request(
            Action::SetConfigOption,
            "session/set_config_option",
            json!({"configId":config_id,"value":value}),
            deadline,
            deadline,
        )
    }
    /// Sends text content only. Rich content is deliberately outside this subset;
    /// one prompt may be active. Ticket drop does not cancel or resend the prompt.
    pub fn prompt(&self, text: &str, deadline: Instant) -> Result<RequestTicket, AcpError> {
        self.prompt_before(text, deadline, deadline)
    }
    pub(crate) fn prompt_before(
        &self,
        text: &str,
        admit_by: Instant,
        deadline: Instant,
    ) -> Result<RequestTicket, AcpError> {
        self.check_text(text)?;
        self.request(
            Action::Prompt,
            "session/prompt",
            json!({"prompt":[{"type":"text","text":text}]}),
            admit_by,
            deadline,
        )
    }
    /// Queues `session/cancel` and explicit cancelled outcomes for every outstanding
    /// permission. The returned ticket proves write completion only; the prompt
    /// remains active until its original response or connection termination. Any later
    /// prompt enters the transport after this cancellation.
    pub fn cancel(&self, deadline: Instant) -> Result<RequestTicket, AcpError> {
        self.shared.cancel(None, deadline)
    }
    /// Admit a facade interrupt only for its own outstanding, flushed prompt.
    #[cfg(feature = "session")]
    pub(crate) fn cancel_prompt(
        &self,
        prompt: &str,
        deadline: Instant,
    ) -> Result<RequestTicket, AcpError> {
        self.shared.cancel(Some(prompt), deadline)
    }
    /// Whether the agent sent anything of its own (a notification or a request) from the
    /// moment the prompt request `id` was handed to the writer until its response. `true`
    /// too for a request that isn't the last prompt, about which nothing is known. A
    /// record that the transport had read before its writer took the prompt doesn't
    /// count, even if it is routed afterwards: the agent sent it before it could read the
    /// prompt. For the session facade, which tells a refused turn from a failed one by
    /// it: it depends only on the order of the agent's records and that write, never on
    /// when events are read.
    #[cfg(feature = "session")]
    pub(crate) fn prompt_was_active(&self, id: &str) -> bool {
        let state = lock(&self.shared.state);
        let prompt = state.prompt_activity.as_ref();
        prompt
            .filter(|(prompt, _)| prompt == id)
            .is_none_or(|(_, active)| *active)
    }
    fn check_text(&self, text: &str) -> Result<(), AcpError> {
        if text.len() > self.shared.limits.max_frame_bytes {
            return Err(Error::InputTooLarge {
                size: text.len(),
                limit: self.shared.limits.max_frame_bytes,
            }
            .into());
        }
        Ok(())
    }
    fn mcp_servers(&self) -> Value {
        #[cfg(feature = "tools")]
        {
            self.shared.mcp_servers.clone()
        }
        #[cfg(not(feature = "tools"))]
        {
            json!([])
        }
    }

    fn request(
        &self,
        action: Action,
        method: &str,
        mut params: Value,
        admit_by: Instant,
        deadline: Instant,
    ) -> Result<RequestTicket, AcpError> {
        validate_json(&params, self.shared.limits.max_frame_bytes)?;
        let mut state = lock(&self.shared.state);
        self.shared.check_open(&state, admit_by.min(deadline))?;
        match &action {
            Action::Initialize if state.snapshot.initialized.is_some() || state.mutation => {
                return Err(AcpError::InvalidState);
            }
            Action::New | Action::Restore { .. } => {
                if state.snapshot.initialized.is_none()
                    || state.snapshot.session_id.is_some()
                    || state.mutation
                {
                    return Err(AcpError::InvalidState);
                }
                if !params["cwd"]
                    .as_str()
                    .is_some_and(|cwd| std::path::Path::new(cwd).is_absolute())
                {
                    return Err(AcpError::InvalidState);
                }
                if matches!(action, Action::Restore { .. }) {
                    let caps = &state.snapshot.initialized.as_ref().unwrap()["agentCapabilities"];
                    let supported = if method == "session/load" {
                        caps["loadSession"].as_bool() == Some(true)
                    } else {
                        caps["sessionCapabilities"]["resume"].is_object()
                    };
                    if !supported {
                        return Err(AcpError::InvalidState);
                    }
                }
                if params["mcpServers"]
                    .as_array()
                    .is_some_and(|servers| servers.iter().any(|s| s["type"] == "http"))
                    && state
                        .snapshot
                        .initialized
                        .as_ref()
                        .is_none_or(|v| v["agentCapabilities"]["mcpCapabilities"]["http"] != true)
                {
                    return Err(Error::Unsupported(
                        "ACP agent did not advertise HTTP MCP support".into(),
                    )
                    .into());
                }
            }
            Action::Prompt => {
                if state.snapshot.prompting || state.mutation {
                    return Err(AcpError::Busy);
                }
                let id = state
                    .snapshot
                    .session_id
                    .as_ref()
                    .ok_or(AcpError::InvalidState)?;
                params["sessionId"] = json!(id);
            }
            Action::SetMode(_) | Action::SetConfigOption => {
                if state.mutation {
                    return Err(AcpError::Busy);
                }
                let snapshot = &state.snapshot;
                let id = snapshot.session_id.as_ref();
                let id = id.ok_or(AcpError::InvalidState)?;
                let offered = match (&action, &params["configId"], &params["value"]) {
                    (Action::SetMode(mode), ..) => snapshot.offers_mode(mode),
                    (_, Value::String(option), Value::String(value)) => {
                        snapshot.offers_value(option, value)
                    }
                    _ => false,
                };
                if !offered {
                    return Err(AcpError::NotOffered);
                }
                params["sessionId"] = json!(id);
            }
            _ => {}
        }
        let id = next_id(&mut state, self.shared.generation)?;
        let ticket = self.shared.enqueue(
            &mut state,
            Some(id.clone()),
            action.clone(),
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
            false,
            deadline,
        )?;
        match action {
            Action::Initialize | Action::New | Action::SetMode(_) | Action::SetConfigOption => {
                state.mutation = true;
            }
            Action::Restore { id, .. } => {
                state.mutation = true;
                state.snapshot.session_id = Some(id);
            }
            Action::Prompt => {
                state.snapshot.prompting = true;
                state.prompt_activity = Some((id, false));
            }
            Action::Cancel | Action::Control => {}
        }
        drop(state);
        self.shared.wake();
        Ok(ticket)
    }
}
impl Drop for AcpClient {
    fn drop(&mut self) {
        self.close();
    }
}
