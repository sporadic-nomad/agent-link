//! Printed output: fixed words, and the label for why a check stopped. Also the fixed
//! sign-in samples.

macro_rules! labels {
    ($($name:ident = $text:literal,)*) => {
        /// Every word these tests can report.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub(super) enum Label { $($name,)* }
        impl Label {
            pub(super) const ALL: &[Self] = &[$(Self::$name,)*];
            pub(super) fn text(self) -> &'static str {
                match self { $(Self::$name => $text,)* }
            }
        }
    };
}

labels! {
    AcceptedNotReported = "accepted-not-reported",
    AfterFirstInput = "after-first-input",
    AdapterStopped = "adapter-stopped",
    Assistant = "assistant",
    Baseline = "baseline",
    BeforeInput = "before-input",
    Blocked = "blocked",
    Completed = "completed",
    ConfigAllowAll = "config-content-allow-all",
    ControlResponse = "control-response",
    CouldNotRun = "could-not-run",
    Covered = "covered",
    Different = "different",
    EndedBeforeReady = "ended-before-ready",
    Failed = "failed",
    FileWrite = "file-write-failed",
    ForwardedFromChild = "forwarded-from-child",
    ForwardedUnmarked = "forwarded-unmarked",
    Inconclusive = "inconclusive",
    KeptSaved = "kept-saved",
    LimitTooShort = "limit-too-short",
    MainSession = "main-session",
    Matched = "matched",
    Missing = "missing",
    Mismatched = "mismatched",
    NeedsTurn = "needs-turn-first",
    NoAnswer = "no-answer-before-deadline",
    NormalSettings = "normal-settings",
    None = "none",
    NotAdvertised = "not-advertised",
    NotCovered = "not-covered",
    NotObserved = "not-observed",
    NotOptedIn = "not-opted-in",
    NotProven = "not-proven",
    NotReported = "not-reported",
    NotSignedIn = "not-signed-in",
    Offered = "offered",
    One = "one",
    Advertised = "advertised",
    Other = "other",
    OutputTooLarge = "output-too-large",
    OutputUnreadable = "output-unreadable",
    Panicked = "unexpected-panic",
    OptionAllowAlways = "allow_always",
    OptionAllowOnce = "allow_once",
    OptionRejectAlways = "reject_always",
    OptionRejectOnce = "reject_once",
    Passed = "passed",
    PrivateFolder = "private-folder-failed",
    ProcessesLeft = "processes-left",
    ProgramMissing = "program-missing",
    ProgramUnexpected = "program-unexpected",
    ProtocolOne = "1",
    Ready = "ready",
    RefusedAuthentication = "refused-authentication",
    RefusedOther = "refused-other",
    Rejected = "rejected",
    ReportedDifferent = "reported-different",
    ReportedIgnored = "reported-ignored",
    ReportedSame = "reported-same",
    Requested = "requested",
    Result = "result",
    SafeMode = "safe-mode",
    SandboxUnproven = "sandbox-unproven",
    SessionFailed = "session-failed",
    Several = "several",
    SignedIn = "signed-in",
    StartFailed = "start-failed",
    Started = "started",
    StartsWithoutKey = "starts-without-key",
    StopCancelled = "cancelled",
    StopMaxTokens = "max_tokens",
    StopMaxTurnRequests = "max_turn_requests",
    StopOther = "other-stop-reason",
    StopRefusal = "refusal",
    StreamEvent = "stream-event",
    Subagent = "subagent",
    SystemHook = "system-hook",
    SystemInit = "system-init",
    SystemOther = "system-other",
    SystemState = "system-session-state",
    SystemStatus = "system-status",
    Unchanged = "unchanged",
    Unknown = "unknown",
    User = "user",
    VersionChanged = "version-changed",
    VersionUnexpected = "version-unexpected",
    VersionUnknown = "version-unknown",
    WorksOnlyWithKey = "works-only-with-key",
    Yes = "yes",
    No = "no",
    AuthNone = "none",
    AuthClaudeAi = "claude.ai",
    AuthApiKey = "api_key",
    AuthApiKeyHelper = "api_key_helper",
    AuthOauthToken = "oauth_token",
    AuthThirdParty = "third_party",
    AuthChatGpt = "chatgpt",
    AuthAccessToken = "access-token",
    AuthPersonalToken = "personal-access-token",
    AuthBedrockKey = "bedrock-api-key",
    AuthBedrockAws = "bedrock-aws-keys",
    AuthWorkload = "workload-identity",
}

pub(super) fn say(what: &'static str, label: Label) {
    println!("evidence {what}: {}", label.text());
}

/// Only for what the sandboxed checks' own server and sandbox count. Other counts could
/// show something about the local setup, so they use [`amount`] or [`yes`].
pub(super) fn count(what: &'static str, n: usize) {
    println!("evidence {what}: {n}");
}

pub(super) fn amount(n: usize) -> Label {
    match n {
        0 => Label::None,
        1 => Label::One,
        _ => Label::Several,
    }
}

pub(super) fn yes(flag: bool) -> Label {
    if flag { Label::Yes } else { Label::No }
}

/// Saves a sign-in sample if `AGENT_LINK_EVIDENCE_SAMPLE` names a file. `text` holds only
/// fixed text chosen by a label, never output. Nothing else is ever saved.
pub(super) fn save_sign_in_sample(text: &str) -> Check<()> {
    if let Some(path) = std::env::var_os("AGENT_LINK_EVIDENCE_SAMPLE") {
        std::fs::write(path, text).map_err(|_| Stop(Label::FileWrite))?;
        say("sample", Label::Completed);
    }
    Ok(())
}

/// Why a check stopped. Never carries CLI output.
#[derive(Clone, Copy, Debug)]
pub(super) struct Stop(pub(super) Label);
pub(super) type Check<T> = Result<T, Stop>;
