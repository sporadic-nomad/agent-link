use super::Shared;
use crate::protocol::{Completion, Queue};
use crate::rpc::{RpcTransportError, RpcWriteOutcome};
use serde_json::Value;
use std::fmt;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

/// Retention of native event envelopes; metadata and request results are independent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum NativeEvents {
    /// Preserve additive native fields (default).
    #[default]
    Retain,
    /// Keep portable observations only; permission capabilities retain their params.
    Omit,
}
/// Connection options; no host callbacks or automatic approval policy are installed.
#[derive(Clone, Copy, Debug, Default)]
#[non_exhaustive]
pub struct AcpOptions {
    /// Finite resource budgets.
    pub limits: AcpLimits,
    /// Native event retention; results and latest terminal metadata remain available.
    pub native_events: NativeEvents,
}

/// Finite adapter budgets, separate from the underlying transport's limits.
/// Byte budgets count serialized frames and extracted strings, with parsed JSON
/// bounded by frame size and serde_json's recursion limit. Host-retained events,
/// results and capability metadata are host-owned memory.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct AcpLimits {
    /// Maximum incoming/outgoing frame including newline. Default: 1 MiB.
    pub max_frame_bytes: usize,
    /// Ordinary requests awaiting a response or write completion. Default: 32.
    pub pending_requests: usize,
    /// Serialized ordinary requests retained through response and write completion. Default: 4 MiB.
    pub pending_bytes: usize,
    /// Reserved control operations (interrupts, replies and notifications). Default: 8.
    pub control_capacity: usize,
    /// Separate serialized control budget. Default: 2 MiB.
    pub control_bytes: usize,
    /// Pending host approvals. Default: 16.
    pub approvals: usize,
    /// Pending approval frame bytes plus extracted origin strings. Default: 2 MiB.
    pub approval_bytes: usize,
    /// Unread host events. Default: 64.
    pub events: usize,
    /// Unread frame bytes plus projection strings and permission params.
    /// Fixed overhead is bounded by events. Default: 4 MiB.
    pub event_bytes: usize,
    /// Time allowed for a host approval, measured from ingress. Default: 5 minutes.
    pub approval_timeout: Duration,
    /// Time allowed for internal control writes. Default: 10 seconds.
    pub control_timeout: Duration,
}

impl Default for AcpLimits {
    fn default() -> Self {
        Self {
            max_frame_bytes: 1024 * 1024,
            pending_requests: 32,
            pending_bytes: 4 * 1024 * 1024,
            control_capacity: 8,
            control_bytes: 2 * 1024 * 1024,
            approvals: 16,
            approval_bytes: 2 * 1024 * 1024,
            events: 64,
            event_bytes: 4 * 1024 * 1024,
            approval_timeout: Duration::from_secs(300),
            control_timeout: Duration::from_secs(10),
        }
    }
}

/// Sticky connection termination, available even when the event consumer is stalled.
/// Diagnostics contain no prompts, command arguments, stderr or provider error text.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Failure {
    /// The owner closed the adapter.
    #[error("ACP connection closed")]
    Closed,
    /// The child ended its stdout or the transport disconnected.
    #[error("ACP connection reached EOF")]
    Eof,
    /// A transport-level failure.
    #[error("ACP transport failed: {0}")]
    Transport(RpcTransportError),
    /// A write could not be admitted to the transport. Failed admitted receipts drain
    /// preceding native frames and terminate through EOF, a transport error or deadline.
    /// Never for a write that the transport refused because its deadline had passed: that
    /// is [`Self::DeadlineExceeded`].
    #[error("ACP write failed")]
    WriteFailed,
    /// An admitted request's total deadline expired, also when the transport refused its
    /// write for that reason. Execution may be unknown.
    #[error("ACP request deadline exceeded")]
    DeadlineExceeded,
    /// A host approval expired. No permission is granted by this outcome.
    #[error("ACP permission deadline exceeded")]
    ApprovalExpired,
    /// Host events could not be retained within their count/byte budgets.
    #[error("ACP event consumer lagged or disconnected")]
    ConsumerLagged,
    /// The finite server request/control registry filled.
    #[error("ACP control capacity exhausted")]
    Overloaded,
    /// Invalid JSON/envelope, missing required fields, or conflicting native identity.
    #[error("invalid ACP protocol message")]
    Protocol,
}

/// Local refusal, before an ordinary request is published. No automatic retry occurs.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum AcpError {
    /// Spawn, transport preflight, or host input validation failed.
    /// `crate::Error::Closed` also refuses new requests after observed input closure
    /// while the adapter can still drain native output without a terminal failure.
    #[error(transparent)]
    Transport(#[from] crate::Error),
    /// Adapter is terminal.
    #[error("ACP connection is closed: {0}")]
    Closed(Failure),
    /// Initialize first; this pilot owns at most one session per connection.
    #[error("operation is invalid in the current ACP state")]
    InvalidState,
    /// A prompt is active or a session mutation awaits acknowledgement.
    #[error("ACP session is busy")]
    Busy,
    /// The token was answered, cancelled, expired or belongs to a closed connection.
    /// Observed input-only closure also refuses replies without consuming the token.
    #[error("ACP permission is no longer pending")]
    StaleApproval,
    /// An unoffered decision was refused without consuming the token or approving.
    #[error("ACP permission decision was not offered")]
    InvalidDecision,
    /// The session doesn't currently offer this mode, option or value. Nothing was sent.
    #[error("ACP session does not offer this mode, option or value")]
    NotOffered,
}

/// Terminal request observation. A successful response acknowledges the native
/// method; it does not imply turn completion. Unknown outcomes must never be resent
/// automatically. Payloads are deliberately omitted from Debug.
#[derive(Clone)]
#[non_exhaustive]
pub enum RequestOutcome {
    /// Native method returned successfully, preserving additive result fields.
    Response(Arc<Value>),
    /// A notification or reverse reply was written and flushed. This is transport
    /// evidence only: no native response, approval effect or cancellation is inferred.
    Written,
    /// Native error, preserving its numeric code, message and optional data.
    RemoteError(Arc<Value>),
    /// No bytes were emitted: the request was not dispatched, or its receipt proves no emission.
    NotSent(Failure),
    /// No native result was observed; bytes may have reached the provider.
    OutcomeUnknown {
        /// Why observation ended.
        failure: Failure,
        /// Last terminal transport receipt, if available. Written is not native acceptance.
        write: Option<RpcWriteOutcome>,
    },
}

impl fmt::Debug for RequestOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Written => f.write_str("Written"),
            Self::Response(_) => f.write_str("Response(<redacted>)"),
            Self::RemoteError(_) => f.write_str("RemoteError(<redacted>)"),
            Self::NotSent(reason) => f.debug_tuple("NotSent").field(reason).finish(),
            Self::OutcomeUnknown { failure, write } => f
                .debug_struct("OutcomeUnknown")
                .field("failure", failure)
                .field("write", write)
                .finish(),
        }
    }
}

/// Generation-scoped request observation. Dropping it does not cancel remote work.
/// Completion is independent of event consumption, with no adapter completion history.
/// A native response observed before its request deadline remains authoritative even
/// when the transport settled its write receipt as uncertain before delivering that response.
#[derive(Clone)]
pub struct RequestTicket {
    pub(super) id: String,
    pub(super) completion: Arc<Completion<RequestOutcome>>,
}

impl RequestTicket {
    /// Generation-scoped monotonic wire ID; empty for notifications and reverse replies.
    pub fn id(&self) -> &str {
        &self.id
    }
    /// Sticky outcome, if settled.
    pub fn outcome(&self) -> Option<Arc<RequestOutcome>> {
        self.completion.get()
    }
    /// Blocks until the observation deadline. None does not cancel the request; its
    /// admission deadline still applies. Use a blocking worker in async applications.
    pub fn wait_until(&self, deadline: Instant) -> Option<Arc<RequestOutcome>> {
        self.completion.wait_until(deadline)
    }

    /// The completion, for the session facade's async reply tickets.
    #[cfg(all(feature = "session", feature = "tokio"))]
    pub(crate) fn completion(&self) -> &Completion<RequestOutcome> {
        &self.completion
    }
}

/// Current connection state. Native metadata is bounded by the frame budget.
#[derive(Clone, Default)]
pub struct Snapshot {
    /// Complete initialize result, including additive capability fields.
    pub initialized: Option<Arc<Value>>,
    /// Managed or provisionally restoring native session identity.
    pub session_id: Option<String>,
    /// A prompt awaits its native response; cancellation does not clear this.
    pub prompting: bool,
    /// Sticky terminal reason, independent of event consumption.
    pub failure: Option<Failure>,
    /// Latest native prompt result/error, committed before event publication.
    pub last_prompt: Option<PromptObservation>,
    /// The session's native `SessionModeState`: `currentModeId` and `availableModes`.
    /// `None` if the agent offers no modes, or if its last report was invalid, so the
    /// current mode isn't known. Updates are stored before their event is published, and
    /// responses before their ticket settles.
    ///
    /// A successful [`session_set_mode`](super::AcpClient::session_set_mode) sets
    /// `currentModeId`, because its response doesn't repeat it. **This doesn't change the
    /// matching entry in [`config_options`](Self::config_options), or the other way
    /// around.** Only the agent can report that.
    pub modes: Option<Arc<Value>>,
    /// The session's native `configOptions` array, such as its model and reasoning effort.
    /// Every report replaces the whole list. `None` if the agent offers none, or if its
    /// last report was invalid, so the current values aren't known. Stored at the same
    /// times as [`modes`](Self::modes).
    pub config_options: Option<Arc<Value>>,
}

impl Snapshot {
    /// The first config option in `category`, such as `model`, `mode` or `thought_level`.
    /// It has the `id`, `currentValue` and `options` that
    /// [`session_set_config_option`](super::AcpClient::session_set_config_option) needs.
    ///
    /// ACP says that categories are only hints for a UI, and an agent can leave them out.
    /// `None` doesn't prove that there's no such option, so also check
    /// [`config_options`](Self::config_options).
    pub fn config_option(&self, category: &str) -> Option<&Value> {
        let mut options = self.config_options.as_ref()?.as_array()?.iter();
        options.find(|option| option["category"] == category)
    }

    /// Whether the session's modes include `id`.
    pub(super) fn offers_mode(&self, id: &str) -> bool {
        let modes = self.modes.as_ref();
        let modes = modes.and_then(|modes| modes["availableModes"].as_array());
        modes.is_some_and(|modes| modes.iter().any(|mode| mode["id"] == id))
    }

    /// Whether `value` is a choice of the `select` option `id`, alone or in a group.
    pub(super) fn offers_value(&self, id: &str, value: &str) -> bool {
        let has = |choices: &Value| {
            let choices = choices.as_array();
            choices.is_some_and(|choices| choices.iter().any(|choice| choice["value"] == value))
        };
        let options = self.config_options.as_ref();
        let mut options = options.and_then(|all| all.as_array()).into_iter().flatten();
        options
            .find(|option| option["id"] == id)
            .filter(|option| option["type"] == "select")
            .is_some_and(|option| {
                let groups = option["options"].as_array().into_iter().flatten();
                has(&option["options"]) || groups.into_iter().any(|group| has(&group["options"]))
            })
    }

    /// Stores what a new or restored session reports. If it leaves one out, values from
    /// updates sent during the restore are kept.
    pub(super) fn set_controls(&mut self, session: &Value) {
        if let Some(modes) = session.get("modes") {
            let valid = modes["currentModeId"].is_string() && modes["availableModes"].is_array();
            self.modes = valid.then(|| Arc::new(modes.clone()));
        }
        if let Some(options) = session.get("configOptions") {
            self.set_config_options(options);
        }
    }

    /// Anything but a list makes the current values unknown.
    pub(super) fn set_config_options(&mut self, options: &Value) {
        self.config_options = options.is_array().then(|| Arc::new(options.clone()));
    }

    /// A report without a mode makes the current one unknown.
    pub(super) fn set_current_mode(&mut self, id: Option<&str>) {
        match (id, &mut self.modes) {
            (Some(id), Some(modes)) => Arc::make_mut(modes)["currentModeId"] = id.into(),
            _ => self.modes = None,
        }
    }
}

/// Latest terminal prompt observation, independent of event consumption.
/// Retains complete native result/error including additive usage or stop metadata.
#[derive(Clone)]
pub struct PromptObservation {
    /// Native session/request and transport ordering; ACP turn ID remains absent.
    pub context: crate::portable::EventContext,
    /// Only native Response or RemoteError; no text/write is interpreted as terminal.
    pub outcome: RequestOutcome,
}

/// Bounded arrival-ordered observation; payloads are sensitive and have no Debug.
#[derive(Clone)]
pub struct AcpEvent {
    /// Conservative versioned interpretation.
    pub portable: crate::portable::EventV1,
    /// Original envelope, including unknown fields.
    pub native: Option<Arc<Value>>,
    /// Only permission requests carry a reply capability.
    pub permission: Option<Permission>,
}

/// An event as the adapter queues it. [`AcpEvent`] keeps its public shape; what only the
/// session facade needs travels beside it.
pub(crate) struct QueuedEvent {
    pub(crate) event: AcpEvent,
    /// A response to one of this client's requests, as opposed to the agent's own
    /// notification or request. The two directions number their requests separately, so
    /// an agent's request can carry the method and ID of one that this client has
    /// outstanding. For the session facade, which correlates responses without the
    /// native envelope.
    #[cfg_attr(not(feature = "session"), allow(dead_code))]
    pub(crate) response: bool,
}

/// Single consumer; dropping it does not cancel admitted work.
pub struct AcpEvents(pub(super) Arc<Queue<QueuedEvent>>);
impl AcpEvents {
    /// Waits on the current thread until an event, closure or deadline.
    pub fn recv_until(&self, deadline: Instant) -> Option<AcpEvent> {
        self.0.recv_until(deadline).map(|queued| queued.event)
    }

    /// [`recv_until`](Self::recv_until) with the adapter's marker, for the session facade.
    #[cfg(feature = "session")]
    pub(crate) fn recv_queued_until(&self, deadline: Instant) -> Option<QueuedEvent> {
        self.0.recv_until(deadline)
    }

    /// Refuses further publication, so the next event fails the connection with
    /// [`Failure::ConsumerLagged`], as a dropped Codex receiver does. Queued events stay
    /// readable. For the session facade's dropped receiver.
    #[cfg(feature = "session")]
    pub(crate) fn close(&self) {
        self.0.close();
    }

    /// The queue, for the session facade's async receive.
    #[cfg(all(feature = "session", feature = "tokio"))]
    pub(crate) fn queue(&self) -> &Queue<QueuedEvent> {
        &self.0
    }
}

/// Single-use permission capability bound to a connection, request and session.
/// Clones share the registry entry; no reply is inferred from a label or option kind.
#[derive(Clone)]
pub struct Permission {
    pub(super) id: Value,
    pub(super) deadline: Instant,
    pub(super) origin: (crate::SessionId, u64),
    pub(super) shared: Weak<Shared>,
    pub(super) key: String,
    pub(super) nonce: u64,
    /// Exact complete request params, including offered option IDs and tool details.
    pub(super) request: Arc<Value>,
}
impl Permission {
    /// Complete immutable original native parameters. Reading is not a freshness check.
    pub fn request(&self) -> &Value {
        &self.request
    }
    /// Exact immutable native reverse request identity.
    pub fn request_id(&self) -> &Value {
        &self.id
    }
    /// Absolute local capability deadline.
    pub fn deadline(&self) -> Instant {
        self.deadline
    }
    /// Local generation and ingress sequence.
    pub fn origin(&self) -> (crate::SessionId, u64) {
        self.origin
    }
    /// Chooses an exactly offered option. Invalid choices never authorize execution.
    pub fn select(&self, option_id: &str) -> Result<RequestTicket, AcpError> {
        self.reply(Some(option_id))
    }
    /// Explicit native cancelled outcome; this is not an approval.
    pub fn cancel(&self) -> Result<RequestTicket, AcpError> {
        self.reply(None)
    }
    fn reply(&self, option: Option<&str>) -> Result<RequestTicket, AcpError> {
        let shared = self.shared.upgrade().ok_or(AcpError::StaleApproval)?;
        shared.permission_reply(&self.key, self.nonce, option)
    }
}
