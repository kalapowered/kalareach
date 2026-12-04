//! The least control frame a network peer may declare, held at the hello of the daemon's door.
//!
//! A device says in its hello how large a control frame it can receive. The daemon's door refuses
//! a device that declares less than the floor before any application frame and before the
//! connection is admitted, and a device that declares the floor or more connects. These tests
//! drive that through a real daemon and a real paired device: KR-REQ-09.22.
//!
//! | Row | What proves it |
//! | --- | --- |
//! | KR-REQ-09.22 | `a_device_that_declares_less_than_the_floor_is_refused_at_the_door_and_one_at_the_floor_connects`, `the_default_declaration_is_not_below_the_floor` |

mod net_support;

use std::time::Duration;

use kr_controller::config::ceilings::CONTROL_FRAME_FLOOR_BYTES;
use kr_protocol::error::ErrorCode;
use kr_protocol::hello::ReceiveLimits;
use kr_protocol::method::Method;
use kr_protocol::question::{QuestionReadParams, QuestionReadResult};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{Nullable, U64};

use net_support::environment::{Environment, from};
use net_support::{Device, RawDevice, pair_with};

/// KR-REQ-09.22: a device that declares 262,143 bytes is refused at the hello with
/// `InvalidArgument` and the words that name the field and the value, so it gets no connection;
/// a device that declares 262,144 connects and reads an answer; and a device that declares the
/// default connects.
///
/// Red until the floor is built: the door has no floor of its own, so it admits the device that
/// declares 262,143.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_device_that_declares_less_than_the_floor_is_refused_at_the_door_and_one_at_the_floor_connects()
 {
    let wait = Duration::from_secs(60);
    let environment = Environment::start().await;
    let rights = [ActionRight::SessionView];
    let all = QuestionReadParams {
        session_id: environment.worker.session_id,
        question_id: Nullable::null(),
        include_resolved: true,
    };
    let declaring = |bytes: u64| ReceiveLimits {
        max_control_frame_len: U64::new(bytes),
        ..ReceiveLimits::default()
    };
    assert_eq!(
        ReceiveLimits::default().max_control_frame_len.get(),
        1_048_576,
        "the default declaration is the compiled maximum"
    );

    // A device that declares one byte below the floor.
    let below = declaring(262_143);
    assert_eq!(below.max_control_frame_len.get(), 262_143);
    let device = Device::create().await;
    let record = pair_with(
        &environment.host,
        &device,
        &environment.owner,
        from(&rights, 1),
    )
    .await;
    let outcome = tokio::time::timeout(
        wait,
        RawDevice::admitted_receiving(&environment.host, &device, &record, below),
    )
    .await
    .expect("the hello of a device below the floor ends in time");
    let refused = match outcome {
        Ok(admitted) => {
            admitted.close();
            panic!(
                "a device that declares 262,143 bytes is refused at the hello, and was admitted"
            );
        }
        Err(refused) => refused,
    };
    let kr_client::ClientError::Transport(kr_transport::TransportError::Refused(error)) = &refused
    else {
        panic!("the door's refusal is the host's typed refusal at the hello, not {refused:?}");
    };
    assert_eq!(error.code, ErrorCode::InvalidArgument, "{error}");
    assert_eq!(
        error.message,
        "max_control_frame_len is 262143; this host needs at least 262144 for a network \
         connection; raise it on the side that declared it"
    );

    // A device that declares the floor itself, and one that declares the default.
    for (declared, name) in [(262_144, "the floor"), (1_048_576, "the default")] {
        let limits = declaring(declared);
        assert_eq!(limits.max_control_frame_len.get(), declared, "{name}");
        let device = Device::create().await;
        let record = pair_with(
            &environment.host,
            &device,
            &environment.owner,
            from(&rights, 1),
        )
        .await;
        let outcome = tokio::time::timeout(
            wait,
            RawDevice::admitted_receiving(&environment.host, &device, &record, limits),
        )
        .await
        .expect("the hello of a device at the floor ends in time");
        let connection = match outcome {
            Ok(connection) => connection,
            Err(refused) => {
                panic!("a device that declares {name} ({declared} bytes) connects: {refused:?}")
            }
        };
        let answered = tokio::time::timeout(wait, connection.read(Method::QuestionRead, &all))
            .await
            .expect("the answer arrives in time")
            .expect("a connected device reads an answer");
        let result: QuestionReadResult = answered.to_typed().expect("decodes");
        assert_eq!(result.questions.len(), 0, "{name}: no question was asked");
        connection.close();
    }
    environment.stop().await;
}

/// KR-REQ-09.22: the declaration every production peer makes, `ReceiveLimits::default()`, is at
/// least the floor the daemon's door holds a peer to, so the floor refuses no production peer.
///
/// This case is a relation of two compiled values and holds before the floor is built: it is
/// what makes the floor harmless to every peer that keeps the default.
#[test]
fn the_default_declaration_is_not_below_the_floor() {
    let declared = ReceiveLimits::default().max_control_frame_len.get();
    assert!(declared > 0, "the default declares a control frame size");
    assert!(
        declared >= CONTROL_FRAME_FLOOR_BYTES,
        "the default declaration {declared} is below the floor {CONTROL_FRAME_FLOOR_BYTES}"
    );
}
