//! 维护告警台账的代次推进、通知投影与确认审计。

use codeagent_plugin_updates_and_operations::maintenance_notice::{
    AcknowledgeError, Ledger, allocate_generation,
};
use std::io;

fn generation(byte: u8) -> String {
    std::str::from_utf8(&[byte; 32]).unwrap().to_owned()
}

#[test]
fn confirmed_incident_is_archived_when_maintenance_ends() {
    let mut ledger = Ledger::empty();
    assert!(
        ledger
            .reconcile(true, None, 100, || Ok(generation(b'a')))
            .unwrap()
    );
    let first = ledger.active_generation().unwrap().to_owned();
    let pending = ledger.pending(&first).unwrap().unwrap();
    assert_eq!(pending.severity, "warning");
    assert_eq!(pending.category, "maintenance");

    let acknowledgement = ledger
        .acknowledge(
            &first,
            &pending.notification_id,
            &pending.event_id,
            0,
            "request",
            "key",
        )
        .unwrap();
    assert!(acknowledgement.changed);
    assert_eq!(acknowledgement.receipt.event_id, pending.event_id);
    assert!(ledger.pending(&first).unwrap().is_none());

    let mut restored = Ledger::parse(&ledger.to_vec().unwrap()).unwrap();
    assert_eq!(restored.active_generation(), Some(first.as_str()));
    assert!(
        restored
            .reconcile(false, None, 200, || Ok(generation(b'b')))
            .unwrap()
    );
    assert!(restored.active_generation().is_none());

    let mut archived = Ledger::parse(&restored.to_vec().unwrap()).unwrap();
    assert!(
        archived
            .reconcile(true, None, 300, || Ok(generation(b'b')))
            .unwrap()
    );
    let second = archived.active_generation().unwrap().to_owned();
    let next = archived.pending(&second).unwrap().unwrap();
    assert_ne!(next.event_id, pending.event_id);
    assert!(matches!(
        archived.acknowledge(
            &second,
            &next.notification_id,
            &next.event_id,
            0,
            "request-2",
            "key"
        ),
        Err(AcknowledgeError::Conflict)
    ));
    assert!(matches!(
        archived.acknowledge(
            &second,
            &pending.notification_id,
            &pending.event_id,
            0,
            "request",
            "key"
        ),
        Err(AcknowledgeError::NotFound)
    ));
}

#[test]
fn primary_storage_fault_supersedes_a_stale_startup_notice() {
    let mut ledger = Ledger::empty();
    ledger
        .reconcile(true, None, 100, || Ok(generation(b'a')))
        .unwrap();
    let startup = ledger.pending(&generation(b'a')).unwrap().unwrap();
    assert_eq!(startup.severity, "warning");

    let epoch = generation(b'c');
    assert!(
        ledger
            .reconcile(true, Some(&epoch), 200, || Ok(generation(b'b')))
            .unwrap()
    );
    let fault = ledger.pending(&epoch).unwrap().unwrap();
    assert_eq!(fault.severity, "p1");
    assert_ne!(fault.event_id, startup.event_id);

    assert!(
        !ledger
            .reconcile(true, Some(&epoch), 201, || Ok(generation(b'b')))
            .unwrap()
    );
    assert_eq!(
        ledger.pending(&epoch).unwrap().unwrap().event_id,
        fault.event_id
    );
}

#[test]
fn invalid_or_unconfirmed_history_is_rejected() {
    assert!(matches!(
        Ledger::parse(b"invalid contents"),
        Err(error) if error.kind() == io::ErrorKind::InvalidData
    ));

    let mut ledger = Ledger::empty();
    ledger
        .reconcile(true, None, 100, || Ok(generation(b'a')))
        .unwrap();
    let mut bytes = ledger.to_vec().unwrap();
    bytes.push(b'x');
    assert!(matches!(
        Ledger::parse(&bytes),
        Err(error) if error.kind() == io::ErrorKind::InvalidData
    ));
}

#[test]
fn allocated_generations_are_lowercase_hex() {
    let value = allocate_generation().unwrap();
    assert_eq!(value.len(), 32);
    assert!(
        value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    );
}
