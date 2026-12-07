//! Claude process startup and the owned session API.

use super::*;

/// Owned persistent connection. Drop settles tickets immediately; dispatcher then
/// kills/reaps the isolated process tree. No callback executor or async runtime.
pub struct ClaudeSession {
    shared: Arc<Shared>,
}
impl ClaudeSession {
    /// Spawn explicit owned stdio from an [`RpcSpawnSpec`](crate::rpc::RpcSpawnSpec), or
    /// an [`RpcSpawn`] with a final environment step. For resume, supply an exact nonempty provider ID;
    /// appends `--resume=ID` and rejects conflicting resume/continue/session flags, and any
    /// `--` in the launch's arguments, before starting anything. Its ID
    /// is checked with [`ResumeCheck::BeforeInput`]; [`Self::spawn_resumed`] has a choice.
    /// Forces strict UTF-8 and bounded frame/write limits. Does not initialize yet.
    /// The supplied launch controls permissions; built-in profiles default unattended.
    pub fn spawn(
        spawn: impl Into<RpcSpawn>,
        limits: Limits,
        resume: Option<String>,
    ) -> crate::Result<(Self, Events)> {
        Self::spawn_with_options(
            spawn,
            Options {
                limits,
                ..Options::default()
            },
            resume,
        )
    }
    /// Spawn with explicit event retention. Omission never erases snapshots, ticket
    /// outcomes or the immutable native details attached to an approval capability.
    pub fn spawn_with_options(
        spawn: impl Into<RpcSpawn>,
        options: Options,
        resume: Option<String>,
    ) -> crate::Result<(Self, Events)> {
        Self::start(spawn.into(), options, resume, ResumeCheck::default())
    }
    /// [`Self::spawn_with_options`] for the session `resume`, with a choice of when its ID
    /// is checked. [`ResumeCheck::BeforeInput`] gives the same session as that function.
    pub fn spawn_resumed(
        spawn: impl Into<RpcSpawn>,
        options: Options,
        resume: String,
        check: ResumeCheck,
    ) -> crate::Result<(Self, Events)> {
        Self::start(spawn.into(), options, Some(resume), check)
    }
    fn start(
        mut spawn: RpcSpawn,
        options: Options,
        resume: Option<String>,
        resume_check: ResumeCheck,
    ) -> crate::Result<(Self, Events)> {
        let spec = &mut spawn.spec;
        let limits = options.limits;
        #[cfg(feature = "tools")]
        if let Some(tools) = &spec.launch.tools {
            tools.require_backend(crate::tools::McpBackend::Claude)?;
        }
        if !limits_fit(limits, isize::MAX as usize) {
            return Err(Error::InvalidInput("invalid Claude limits".into()));
        }
        if spec.launch.args.iter().any(|a| {
            [
                "--resume",
                "--continue",
                "--session-id",
                "--fork-session",
                "--resume-session-at",
                "-r",
                "-c",
            ]
            .iter()
            .any(|flag| a == flag || a.starts_with(&format!("{flag}=")))
        }) {
            return Err(Error::InvalidInput(
                "Claude identity flags must use explicit adapter resume".into(),
            ));
        }
        if let Some(id) = &resume {
            if id.is_empty() || id.len() >= limits.frame_bytes {
                return Err(Error::InvalidInput("invalid Claude resume ID".into()));
            }
            // A caller-built launch skips `launch_with_options`. After `--`, Claude would
            // read the resume argument as a prompt and start another session.
            if has_end_of_options(&spec.launch.args) {
                return Err(Error::InvalidInput(
                    "Claude launch arguments cannot contain -- with a resume ID: it would hide the resume ID"
                        .into(),
                ));
            }
            spec.launch.args.push(format!("--resume={id}"));
        }
        spec.stdout_utf8 = RpcUtf8Mode::Strict;
        spec.limits.max_stdout_line_bytes = limits.frame_bytes;
        spec.limits.max_stdin_line_bytes = limits.frame_bytes;
        spec.limits.max_pending_stdin_lines = 2;
        spec.limits.max_pending_stdin_bytes = limits.frame_bytes * 2;
        let (child, incoming) = RpcChild::spawn(spawn)?;
        let shared = Arc::new(Shared {
            generation: child.id(),
            limits,
            expected_resume: resume,
            resume_check,
            native_events: options.native_events,
            state: Mutex::new(State::default()),
            events: Queue::new(limits.events, limits.event_bytes),
            transport_error: Arc::default(),
            dispatcher_finished: AtomicBool::new(false),
        });
        let worker = Arc::clone(&shared);
        std::thread::Builder::new()
            .name(format!("agent-link-claude-{}", child.id()))
            .spawn(move || run(worker, child, incoming))
            .map_err(|e| Error::Spawn(format!("Claude dispatcher: {e}")))?;
        Ok((
            Self {
                shared: Arc::clone(&shared),
            },
            Events(Arc::clone(&shared.events)),
        ))
    }
    /// Exact local transport generation; not a provider resume token.
    pub fn generation(&self) -> SessionId {
        self.shared.generation
    }
    /// Latest bounded state, committed before corresponding event publication.
    pub fn snapshot(&self) -> Snapshot {
        lock(&self.shared.state).snapshot.clone()
    }
    /// Sticky terminal reason independent of event queue capacity.
    pub fn failure(&self) -> Option<Failure> {
        self.snapshot().failure
    }
    /// Whether the dispatcher has torn down its child after the session ended. It's bounded
    /// as in [`RpcChild`].
    #[cfg(feature = "probe-models")]
    pub(crate) fn has_finished(&self) -> bool {
        self.shared.dispatcher_finished.load(Ordering::Acquire)
    }
    /// Why the transport failed, if it did.
    #[cfg(any(feature = "probe-models", feature = "session"))]
    pub(crate) fn transport_error(&self) -> Option<RpcTransportError> {
        self.shared.transport_error.get().cloned()
    }
    /// Initialize the pinned minimal control subset (no hooks or SDK MCP bridge).
    /// External MCP servers may be registered through launch configuration, including
    /// the optional tools facade; the CLI owns those connections.
    pub fn initialize(&self, deadline: Instant) -> crate::Result<Ticket> {
        self.shared.enqueue(
            Action::Initialize,
            json!({"subtype":"initialize","hooks":null}),
            deadline,
            true,
        )
    }
    /// Send a user message after initialization. Optional UUID is caller supplied,
    /// preserved exactly, and is never treated as a generated turn identity.
    /// Written means flushed only; results may attribute multiple user messages.
    /// After a resume, [`ResumeCheck`] decides what is accepted before Claude reports its
    /// ID, and whether the first message's deadline also covers that ID.
    pub fn send(&self, text: &str, uuid: Option<&str>, deadline: Instant) -> crate::Result<Ticket> {
        let message = self.user_message(text, uuid)?;
        self.shared
            .admit(Action::Write, message, deadline, false, Bind::None)
            .map(|(ticket, _)| ticket)
    }
    fn user_message(&self, text: &str, uuid: Option<&str>) -> crate::Result<Value> {
        if text.len().saturating_add(uuid.map_or(0, str::len)) >= self.shared.limits.frame_bytes {
            return Err(Error::InvalidInput("Claude message exceeds limit".into()));
        }
        let mut message = json!({"type":"user","message":{"role":"user","content":text},"parent_tool_use_id":null,"session_id":""});
        if let Some(uuid) = uuid {
            message["uuid"] = json!(uuid);
        }
        Ok(message)
    }
    /// [`send`](Self::send) with `uuid`, and the message's [`MessageResults`].
    ///
    /// Its `last` is the last `result` that isn't this message's, because the adapter
    /// read it before the admission (under the same lock), or the transport's reader had
    /// read it when its writer took the message. The transport records that count with
    /// the writer's claim, so it also covers a result that reached the receiver while the
    /// dispatcher was busy and is routed only after the write.
    ///
    /// Its `answer` is the first later result that names `uuid` or no message at all
    /// (`user_message_uuids` and `user_message_uuid`): the end of the message's turn,
    /// which the session facade takes from it. The dispatcher records it as it routes
    /// that result, before the result's event is published, so it's known while the event
    /// is still unread.
    #[cfg(feature = "session")]
    pub(crate) fn send_after_results(
        &self,
        text: &str,
        uuid: &str,
        deadline: Instant,
    ) -> crate::Result<(Ticket, Arc<MessageResults>)> {
        let message = self.user_message(text, Some(uuid))?;
        self.shared
            .admit(Action::Write, message, deadline, false, Bind::Watch(uuid))
    }
    /// Reserved control admission. A successful response is not turn completion.
    /// After a resume, it's refused until Claude reports the expected ID.
    ///
    /// Claude's interrupt names no turn, so any message sent after this call enters the
    /// transport after the interrupt, even while another control frame is being written.
    pub fn interrupt(&self, deadline: Instant) -> crate::Result<Ticket> {
        self.shared.enqueue(
            Action::Control,
            json!({"subtype":"interrupt"}),
            deadline,
            true,
        )
    }
    /// [`interrupt`](Self::interrupt) for the turn of a message sent with
    /// [`send_after_results`](Self::send_after_results): refused with
    /// [`Error::InvalidInput`] once the dispatcher has routed that turn's
    /// [`answer`](MessageResults::answer), whether or not its event has been read. The
    /// check and the admission share the lock that the answer is recorded under.
    ///
    /// Claude's interrupt still names no turn, and one that is admitted before the answer
    /// is routed is written: Claude stops whichever turn is active when it reads it. If
    /// the message's turn has ended and another started by then, such as a background
    /// task's, which the adapter can't see until Claude's records arrive, the other one is
    /// stopped.
    #[cfg(feature = "session")]
    pub(crate) fn interrupt_turn(
        &self,
        message: &MessageResults,
        deadline: Instant,
    ) -> crate::Result<Ticket> {
        let interrupt = json!({"subtype":"interrupt"});
        self.shared
            .admit(
                Action::Control,
                interrupt,
                deadline,
                true,
                Bind::Turn(message),
            )
            .map(|(ticket, _)| ticket)
    }
    /// Settle all tickets and asynchronously tear down the owned process tree.
    pub fn close(&self) {
        self.shared.stop(Failure::Closed);
    }
}
impl Drop for ClaudeSession {
    fn drop(&mut self) {
        self.close();
    }
}
