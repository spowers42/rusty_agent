//! Arbitrary bytes, pushed in arbitrary chunks, through the frame decoder
//! and message decoder. Must never panic or buffer past its bound.
#![no_main]

use libfuzzer_sys::fuzz_target;
use rusty_agent_protocol::frame::FrameDecoder;
use rusty_agent_protocol::{GuestMessage, HostMessage, codec};

fuzz_target!(|data: &[u8]| {
    let Some((&chunk, rest)) = data.split_first() else {
        return;
    };
    let chunk = usize::from(chunk).max(1);
    let mut dec = FrameDecoder::new(4096);
    for piece in rest.chunks(chunk) {
        if dec.push(piece).is_err() {
            return;
        }
        assert!(dec.buffered() <= dec.max_buffered());
        loop {
            match dec.next_frame() {
                Ok(Some(body)) => {
                    let _ = codec::decode::<GuestMessage>(&body);
                    let _ = codec::decode::<HostMessage>(&body);
                }
                Ok(None) => break,
                Err(_) => return,
            }
        }
    }
});
