//! The glance read: the names of its states, and what each level a release speaks at admits of it.
//!
//! A control daemon writes the glance's parameters to a worker and reads its answer under the level
//! the worker stated. This build's own level carries both. The level this release retains was cut
//! before the method existed, so its surface has no definition for either, and the daemon's writer
//! and reader refuse them by name there: nothing is sent to a worker of that level.

use kr_protocol::envelope::ParamsValue;
use kr_protocol::glance::{
    GlanceState, MAX_GLANCE_SESSIONS, SessionGlanceEntry, SessionGlanceParams, SessionGlanceResult,
};
use kr_protocol::ids::SessionId;
use kr_protocol::method::Method;
use kr_protocol::retained::{CodecError, Level, RETAINED, current};
use kr_protocol::scalars::{DurationMs, Nullable, Uuid};

fn one_session() -> SessionId {
    SessionId::new(Uuid::from_bytes([7; 16]))
}

fn params() -> SessionGlanceParams {
    SessionGlanceParams {
        session_ids: vec![one_session()],
    }
}

fn result() -> SessionGlanceResult {
    SessionGlanceResult {
        sessions: vec![SessionGlanceEntry {
            session_id: one_session(),
            state: GlanceState::NeedsYou,
            age_ms: Nullable::some(DurationMs::new(1_500)),
            stands_for_ms: Nullable::null(),
        }],
    }
}

/// The five states are the contract's words, and a state this build does not name reads as the one
/// that says the host could not tell.
#[test]
fn the_states_are_named_as_the_contract_says_and_an_unknown_one_reads_as_not_available() {
    for (state, word) in [
        (GlanceState::Working, "working"),
        (GlanceState::NeedsYou, "needs_you"),
        (GlanceState::Done, "done"),
        (GlanceState::Nothing, "none"),
        (GlanceState::NotAvailable, "not_available"),
    ] {
        let written = serde_json::to_value(state).expect("a state is a word");
        assert_eq!(written, serde_json::json!(word));
        let read: GlanceState = serde_json::from_value(written).expect("a state reads back");
        assert_eq!(read, state);
    }
    let later: GlanceState =
        serde_json::from_value(serde_json::json!("a_state_a_later_host_names")).expect("a word");
    assert_eq!(later, GlanceState::NotAvailable);
}

/// The bound a call is held to is the one the contract names.
#[test]
fn a_call_names_at_most_sixty_four_sessions() {
    assert_eq!(MAX_GLANCE_SESSIONS, 64);
}

/// This build's level writes the glance's parameters and carries both roots, so a refusal under
/// the retained level below is that level's and not a lack of the root in this build's surface.
#[test]
fn this_levels_surface_holds_both_roots_and_writes_the_parameters() {
    assert_eq!(
        kr_protocol::retained::params_root(Method::SessionGlance),
        Some("SessionGlanceParams")
    );
    for root in ["SessionGlanceParams", "SessionGlanceResult"] {
        assert!(
            current().definition(root).is_some(),
            "the surface this build keeps holds {root}"
        );
    }
    Level::this()
        .encode_params(Method::SessionGlance, &params())
        .expect("this build's level writes the parameters");
    let written = Level::this()
        .encode_value(&result())
        .expect("this build's level writes the answer");
    let read: SessionGlanceResult = Level::this()
        .decode_value(&written)
        .expect("this build's level reads the answer");
    assert_eq!(read, result());
}

/// The level this release retains has no definition of the parameters or of the answer: the
/// parameters are refused where they are written, and an answer is refused where it is read.
#[test]
fn the_retained_level_refuses_the_parameters_and_the_answer_by_name() {
    // The control, first: this build's surface and level carry the method, so what the retained
    // level refuses below is that level's own lack and not a lack of the root here.
    assert!(current().definition("SessionGlanceParams").is_some());
    assert!(current().definition("SessionGlanceResult").is_some());
    Level::this()
        .encode_params(Method::SessionGlance, &params())
        .expect("this build's level writes the parameters");

    let level = Level::retained(&RETAINED[0]);
    let refused = level
        .encode_params(Method::SessionGlance, &params())
        .expect_err("the retained level cannot read the parameters");
    assert!(
        matches!(&refused, CodecError::NotInLevel { level, .. } if *level == RETAINED[0].level),
        "the refusal is the retained level's: {refused}"
    );

    let answer: ParamsValue = Level::this()
        .encode_value(&result())
        .expect("this build writes the answer");
    let refused = level
        .decode_value::<SessionGlanceResult>(&answer)
        .expect_err("the retained level has no definition of the answer");
    assert!(
        matches!(&refused, CodecError::NotInSurface(root) if root == "SessionGlanceResult"),
        "the answer is no part of the retained surface: {refused}"
    );
}
