//! A hostile guest: the input is split into frame bodies on NUL bytes and
//! fed to a host session that has sent `Hello` and, once ready, keeps
//! starting executions. Must never panic, and must stay closed after the
//! first violation.
#![no_main]

use std::time::{Duration, Instant};

use libfuzzer_sys::fuzz_target;
use rusty_agent_protocol::{GuestEvent, HostSession, Limits, Violation};

fuzz_target!(|data: &[u8]| {
    let now = Instant::now();
    let Ok(mut session) = HostSession::new(Limits::default(), now) else {
        return;
    };
    let _ = session.hello("fuzz");
    let mut closed = false;
    for body in data.split(|&b| b == 0) {
        let _ = session.exec("print(1)", Duration::from_secs(1));
        let result = session.receive_frame(body, now);
        if closed {
            assert_eq!(result, Err(Violation::Closed));
        }
        match result {
            Ok(GuestEvent::BridgeCall { call_id, .. }) => {
                let _ = session.answer(
                    call_id,
                    rusty_agent_protocol::CallOutcome::Ok {
                        value: serde_json::Value::Null,
                    },
                );
            }
            Ok(_) => {}
            Err(_) => closed = true,
        }
    }
});

