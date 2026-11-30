//! The `serde` feature: the types it covers keep their values and names, and types that can
//! hold secrets or a CLI's whole output have no serde support.

use agent_link::agent::{LaunchPlan, Permissions, RpcLaunch, SignInMethod};
use agent_link::probe::*;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

fn round_trip<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(
    value: T,
    expected: Value,
) {
    assert_eq!(serde_json::to_value(&value).unwrap(), expected);
    assert_eq!(serde_json::from_value::<T>(expected).unwrap(), value);
}

#[test]
fn covered_types_round_trip() {
    round_trip(SignInMethod::ClaudeAi, json!("claude_ai"));
    round_trip(SignInMethod::ChatGpt, json!("chatgpt"));
    round_trip(SignInMethod::Unknown, json!("unknown"));
    round_trip(RuntimeReadiness::Available, json!("available"));
    round_trip(RuntimeReadiness::Missing, json!("missing"));
    round_trip(RuntimeReadiness::Unsupported, json!("unsupported"));
    round_trip(RuntimeReadiness::Untested, json!("untested"));
    round_trip(RuntimeReadiness::Unknown, json!("unknown"));
    for signed_in in [None, Some(true), Some(false)] {
        let result = super::result(true, signed_in);
        round_trip(result, json!({"installed": true, "signed_in": signed_in}));
    }
}

#[cfg(feature = "probe-models")]
#[test]
fn model_lookup_results_round_trip() {
    round_trip(ModelSource::Cli, json!("cli"));
    round_trip(ModelSource::Fallback, json!("fallback"));
    for (error, name) in [
        (ModelProbeError::ProgramMissing, "program_missing"),
        (
            ModelProbeError::ProgramLookupFailed,
            "program_lookup_failed",
        ),
        (ModelProbeError::InvalidEnvironment, "invalid_environment"),
        (ModelProbeError::InvalidCommand, "invalid_command"),
        (ModelProbeError::FolderUnavailable, "folder_unavailable"),
        (ModelProbeError::StartFailed, "start_failed"),
        (ModelProbeError::TimedOut, "timed_out"),
        (ModelProbeError::Failed, "failed"),
        (ModelProbeError::Refused, "refused"),
        (ModelProbeError::NoModels, "no_models"),
        (ModelProbeError::Unreadable, "unreadable"),
        (ModelProbeError::OutputTooLarge, "output_too_large"),
        (ModelProbeError::TooManyModels, "too_many_models"),
        (ModelProbeError::TooManyPages, "too_many_pages"),
        (ModelProbeError::RepeatedCursor, "repeated_cursor"),
        (ModelProbeError::ProfilePanicked, "profile_panicked"),
    ] {
        round_trip(error, json!(name));
    }
    let full = json!({
        "id": "made-up-1",
        "label": "Made-up 1",
        "efforts": ["low", "high"],
        "default_effort": "low",
        "is_default": true,
    });
    // No efforts isn't the same as not knowing which there are.
    let none = json!({
        "id": "made-up-2",
        "label": null,
        "efforts": [],
        "default_effort": null,
        "is_default": false,
    });
    let mut unknown = none.clone();
    unknown["efforts"] = json!(null);
    let expected = json!({"source": "cli", "models": [full, none, unknown]});
    let list: ModelList = serde_json::from_value(expected.clone()).unwrap();
    let efforts: Vec<_> = list.models.iter().map(|m| m.efforts.as_deref()).collect();
    let low_high = ["low".to_owned(), "high".to_owned()];
    assert_eq!(efforts, [Some(&low_high[..]), Some(&[]), None]);
    round_trip(list, expected);

    // Only these are needed, so that lists saved by other versions can be read.
    let short = json!({"source": "fallback", "models": [{"id": "made-up", "future": 1}]});
    let list: ModelList = serde_json::from_value(short).unwrap();
    assert_eq!(list.models[0].id, "made-up");
    assert_eq!(list.models[0].efforts, None);
    assert!(!list.models[0].is_default);
}

/// A type from a newer version is unknown, and its text isn't kept.
#[test]
fn an_unlisted_sign_in_type_is_unknown() {
    let method: SignInMethod = serde_json::from_value(json!("person@example.com")).unwrap();
    assert_eq!(method, SignInMethod::Unknown);
}

/// Fails to compile if the type has the trait, because `pick` is then ambiguous.
macro_rules! assert_lacks {
    ($type:ty, $name:path) => {{
        trait Pick<Marker> {
            fn pick() {}
        }
        impl<T: ?Sized> Pick<()> for T {}
        struct HasTrait;
        impl<T: ?Sized + $name> Pick<HasTrait> for T {}
        <$type as Pick<_>>::pick();
    }};
}

#[test]
fn types_with_secrets_or_output_have_no_serde_support() {
    macro_rules! assert_not_covered {
        ($($type:ty),* $(,)?) => {$(
            assert_lacks!($type, Serialize);
            assert_lacks!($type, DeserializeOwned);
        )*};
    }
    assert_not_covered!(
        Permissions,
        RpcLaunch,
        LaunchPlan,
        ProbeTarget,
        ProbeOptions,
        ProbeReport,
        ProbeObservation,
        ProbeOutcome,
    );
    #[cfg(feature = "probe-models")]
    assert_not_covered!(ModelProbeOptions);
    // It holds configured values.
    assert_lacks!(ProbeTarget, Clone);
}
