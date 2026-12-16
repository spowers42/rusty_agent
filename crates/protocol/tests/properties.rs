//! Property tests: round trips, and no panics or unbounded growth on
//! hostile input.

use std::time::{Duration, Instant};

use proptest::prelude::*;
use rusty_agent_protocol::frame::{FrameDecoder, FrameError};
use rusty_agent_protocol::{
    BridgeError, BridgeErrorCode, BundleRef, CallId, CallOutcome, Encoding, ExecId, ExecStatus,
    FinalAnswer, GuestError, GuestInfo, GuestMessage, HostMessage, HostSession, Limits, Stream,
    StubModule, VersionRange, Violation, WireLimits, codec,
};
use serde_json::{Map, Value};

fn json_value() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::Bool),
        any::<i64>().prop_map(Value::from),
        "[^\u{0}]{0,12}".prop_map(Value::String),
    ];
    leaf.prop_recursive(3, 24, 4, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..4).prop_map(Value::Array),
            prop::collection::btree_map("[a-z_]{1,6}", inner, 0..4)
                .prop_map(|m| Value::Object(m.into_iter().collect())),
        ]
    })
}

fn json_map() -> impl Strategy<Value = Map<String, Value>> {
    prop::collection::btree_map("[a-z_]{1,6}", json_value(), 0..4)
        .prop_map(|m| m.into_iter().collect())
}

fn text() -> impl Strategy<Value = String> {
    ".{0,32}"
}

fn guest_error() -> impl Strategy<Value = GuestError> {
    (text(), text(), prop::option::of(text())).prop_map(|(kind, message, traceback)| GuestError {
        kind,
        message,
        traceback,
    })
}

fn outcome() -> impl Strategy<Value = CallOutcome> {
    prop_oneof![
        json_value().prop_map(|value| CallOutcome::Ok { value }),
        text().prop_map(|message| CallOutcome::Err {
            error: BridgeError {
                code: BridgeErrorCode::Denied,
                message,
            },
        }),
    ]
}

fn host_message() -> impl Strategy<Value = HostMessage> {
    prop_oneof![
        (
            any::<u16>(),
            any::<u16>(),
            text(),
            any::<u32>(),
            any::<u32>()
        )
            .prop_map(|(min, max, session_id, f, p)| HostMessage::Hello {
                versions: VersionRange { min, max },
                encodings: vec![Encoding::Json],
                session_id,
                limits: WireLimits {
                    max_frame_bytes: f,
                    max_pending_calls: p,
                },
            }),
        (
            "[a-z_]{1,8}",
            "[0-9.]{1,6}",
            "[0-9a-f]{64}",
            "[a-z.]{1,10}",
            text()
        )
            .prop_map(
                |(name, version, sha256, module, source)| HostMessage::Install {
                    bundles: vec![BundleRef {
                        name,
                        version,
                        sha256,
                    }],
                    stubs: vec![StubModule { module, source }],
                }
            ),
        (any::<u64>(), text(), any::<u64>()).prop_map(|(e, code, timeout_ms)| HostMessage::Exec {
            exec_id: ExecId(e),
            code,
            timeout_ms,
        }),
        (any::<u64>(), outcome()).prop_map(|(c, outcome)| HostMessage::McpResult {
            call_id: CallId(c),
            outcome,
        }),
        (any::<u64>(), outcome()).prop_map(|(c, outcome)| HostMessage::SubAgentResult {
            call_id: CallId(c),
            outcome,
        }),
        (any::<u64>(), outcome()).prop_map(|(c, outcome)| HostMessage::DecisionResult {
            call_id: CallId(c),
            outcome,
        }),
        any::<u64>().prop_map(|e| HostMessage::Cancel { exec_id: ExecId(e) }),
        any::<u64>().prop_map(|grace_ms| HostMessage::Shutdown { grace_ms }),
    ]
}

fn guest_message(max_exec: u64, max_call: u64) -> impl Strategy<Value = GuestMessage> {
    let exec = (0..=max_exec).prop_map(ExecId);
    let call = (0..=max_call).prop_map(CallId);
    let status = prop_oneof![
        Just(ExecStatus::Ok),
        Just(ExecStatus::Error),
        Just(ExecStatus::Timeout),
        Just(ExecStatus::Cancelled),
    ];
    prop_oneof![
        (0u16..3, text(), text()).prop_map(|(version, v, r)| GuestMessage::Ready {
            version,
            encoding: Encoding::Json,
            guest: GuestInfo {
                version: v,
                runtime: r,
            },
        }),
        (any::<u16>(), any::<u16>(), text()).prop_map(|(min, max, reason)| {
            GuestMessage::Incompatible {
                supported: VersionRange { min, max },
                reason,
            }
        }),
        prop::option::of(guest_error()).prop_map(|error| GuestMessage::InstallDone { error }),
        (exec.clone(), any::<bool>(), text()).prop_map(|(exec_id, err, chunk)| {
            GuestMessage::Output {
                exec_id,
                stream: if err { Stream::Stderr } else { Stream::Stdout },
                chunk,
            }
        }),
        (
            call.clone(),
            exec.clone(),
            "[a-z_]{1,8}|.{0,4}",
            "[a-z_.-]{1,8}|.{0,4}",
            json_map()
        )
            .prop_map(
                |(call_id, exec_id, server, tool, args)| GuestMessage::McpCall {
                    call_id,
                    exec_id,
                    server,
                    tool,
                    args,
                }
            ),
        (
            call.clone(),
            exec.clone(),
            "[a-z_]{1,8}",
            text(),
            json_map()
        )
            .prop_map(|(call_id, exec_id, agent, task, kwargs)| {
                GuestMessage::SubAgentCall {
                    call_id,
                    exec_id,
                    agent,
                    task,
                    kwargs,
                }
            }),
        (call, exec.clone(), json_value()).prop_map(|(call_id, exec_id, request)| {
            GuestMessage::DecisionCall {
                call_id,
                exec_id,
                request,
            }
        }),
        (
            exec,
            status,
            prop::option::of(json_value().prop_map(|value| FinalAnswer { value })),
            prop::option::of(guest_error())
        )
            .prop_map(|(exec_id, status, final_answer, error)| {
                GuestMessage::ExecDone {
                    exec_id,
                    status,
                    final_answer,
                    error,
                }
            }),
        (0u64..8).prop_map(|seq| GuestMessage::Heartbeat { seq }),
    ]
}

/// Feed `wire` to a decoder in chunks cut at `cuts` and collect frames.
fn decode_chunked(wire: &[u8], cuts: &[usize], max: u32) -> Result<Vec<Vec<u8>>, FrameError> {
    let mut dec = FrameDecoder::new(max);
    let mut frames = Vec::new();
    let mut points: Vec<usize> = cuts.iter().map(|c| c % (wire.len() + 1)).collect();
    points.push(0);
    points.push(wire.len());
    points.sort_unstable();
    for w in points.windows(2) {
        dec.push(&wire[w[0]..w[1]])?;
        assert!(dec.buffered() <= dec.max_buffered());
        while let Some(f) = dec.next_frame()? {
            frames.push(f);
        }
    }
    Ok(frames)
}

proptest! {
    #[test]
    fn host_messages_round_trip(msgs in prop::collection::vec(host_message(), 1..6),
                                cuts in prop::collection::vec(any::<usize>(), 0..8)) {
        let max = Limits::default().max_frame_bytes;
        let wire: Vec<u8> = msgs.iter().flat_map(|m| codec::encode(m, max).unwrap()).collect();
        let frames = decode_chunked(&wire, &cuts, max).unwrap();
        let back: Vec<HostMessage> = frames.iter().map(|f| codec::decode(f).unwrap()).collect();
        prop_assert_eq!(back, msgs);
    }

    #[test]
    fn guest_messages_round_trip(msgs in prop::collection::vec(guest_message(u64::MAX, u64::MAX), 1..6),
                                 cuts in prop::collection::vec(any::<usize>(), 0..8)) {
        let max = Limits::default().max_frame_bytes;
        let wire: Vec<u8> = msgs.iter().flat_map(|m| codec::encode(m, max).unwrap()).collect();
        let frames = decode_chunked(&wire, &cuts, max).unwrap();
        let back: Vec<GuestMessage> = frames.iter().map(|f| codec::decode(f).unwrap()).collect();
        prop_assert_eq!(back, msgs);
    }

    #[test]
    fn decoder_survives_arbitrary_bytes(bytes in prop::collection::vec(any::<u8>(), 0..512),
                                        cuts in prop::collection::vec(any::<usize>(), 0..8),
                                        max in 1u32..64) {
        // Errors are fine; panics and unbounded buffering are not.
        let _ = decode_chunked(&bytes, &cuts, max);
    }

    #[test]
    fn session_survives_arbitrary_frames(frames in prop::collection::vec(prop::collection::vec(any::<u8>(), 0..64), 0..16)) {
        let now = Instant::now();
        let mut s = HostSession::new(Limits::default(), now).unwrap();
        s.hello("p").unwrap();
        let mut closed = false;
        for f in &frames {
            let r = s.receive_frame(f, now);
            let failed = r.is_err();
            if closed {
                prop_assert_eq!(r, Err(Violation::Closed));
            }
            closed |= failed;
        }
    }

    /// Drive a session with plausible but adversarial guest messages
    /// interleaved with host actions. The session must never panic, and once
    /// it reports a violation it must stay closed.
    #[test]
    fn session_survives_adversarial_guests(
        steps in prop::collection::vec((guest_message(4, 6), 0u8..4), 0..40)
    ) {
        let t0 = Instant::now();
        let mut s = HostSession::new(Limits { max_pending_calls: 3, ..Limits::default() }, t0).unwrap();
        s.hello("p").unwrap();
        let mut closed = false;
        let mut pending = Vec::new();
        for (i, (msg, action)) in steps.into_iter().enumerate() {
            let now = t0 + Duration::from_millis(i as u64);
            match action {
                0 => { let _ = s.exec("print(1)", Duration::from_secs(1)); }
                1 => { if let Some(c) = pending.pop() { let _ = s.answer(c, CallOutcome::Ok { value: Value::Null }); } }
                2 => { let _ = s.cancel(); }
                _ => {}
            }
            let r = s.receive(msg, now);
            if closed {
                prop_assert_eq!(r, Err(Violation::Closed));
                continue;
            }
            match r {
                Ok(rusty_agent_protocol::GuestEvent::BridgeCall { call_id, .. }) => pending.push(call_id),
                Ok(_) => {}
                Err(_) => { closed = true; prop_assert!(s.is_closed()); }
            }
        }
    }
}

#[test]
fn unknown_fields_and_types_are_rejected() {
    for body in [
        r#"{"type":"heartbeat","seq":1,"extra":true}"#,
        r#"{"type":"tool_call","name":"x"}"#,
        r#"{"seq":1}"#,
        r#"{"type":"exec_done","exec_id":1,"status":"ok","final_answer":null,"error":{"kind":"","message":"","traceback":null,"x":1}}"#,
    ] {
        assert!(
            codec::decode::<GuestMessage>(body.as_bytes()).is_err(),
            "{body}"
        );
    }
    assert!(codec::decode::<GuestMessage>(br#"{"type":"heartbeat","seq":1}"#).is_ok());
}

#[test]
fn deeply_nested_json_is_rejected_without_panicking() {
    let deep = format!(
        r#"{{"type":"decision_call","call_id":1,"exec_id":1,"request":{}{}}}"#,
        "[".repeat(100_000),
        "]".repeat(100_000)
    );
    assert!(codec::decode::<GuestMessage>(deep.as_bytes()).is_err());
}
