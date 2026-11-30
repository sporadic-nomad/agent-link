//! The `serde` feature: the types it covers keep their values and names, and types that can
//! hold secrets or a CLI's output have no serde support.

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
    // It holds configured values.
    assert_lacks!(ProbeTarget, Clone);
}
