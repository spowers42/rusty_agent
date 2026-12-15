//! The protocol reference in `docs/protocol/` is generated from the types
//! in this crate. This test fails when the checked-in schema is stale; run
//! `UPDATE_PROTOCOL_SCHEMA=1 cargo test -p rusty-agent-protocol schema` to
//! regenerate it.

use std::path::PathBuf;

use crate::message::{GuestMessage, HostMessage};

fn check(file: &str, schema: &schemars::Schema) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/protocol")
        .join(file);
    let generated = serde_json::to_string_pretty(schema).unwrap() + "\n";
    if std::env::var_os("UPDATE_PROTOCOL_SCHEMA").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &generated).unwrap();
        return;
    }
    let on_disk = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        on_disk == generated,
        "{} is stale; regenerate with UPDATE_PROTOCOL_SCHEMA=1 cargo test -p rusty-agent-protocol schema",
        path.display()
    );
}

#[test]
fn schema_is_up_to_date() {
    check(
        "host-to-guest.schema.json",
        &schemars::schema_for!(HostMessage),
    );
    check(
        "guest-to-host.schema.json",
        &schemars::schema_for!(GuestMessage),
    );
}
