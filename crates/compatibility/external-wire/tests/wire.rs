//! 验证生成的协议可用，并保持既定 wire 格式。

use external_wire::{FILE_DESCRIPTOR_SET, client, common, plugin, worker};
use prost::Message;

#[test]
fn nonce_preserves_arbitrary_binary_values_and_field_number() {
    let request = worker::HandshakeRequest {
        launch_nonce: vec![0, 0xFF],
        ..Default::default()
    };
    let encoded = request.encode_to_vec();
    assert_eq!(encoded, [0x3A, 0x02, 0x00, 0xFF]);
    assert_eq!(
        worker::HandshakeRequest::decode(&*encoded).unwrap(),
        request
    );
}

#[test]
fn newer_optional_fields_do_not_change_the_baseline_decode() {
    // V1 早期只发送 capability 字段，扩展上下文在解码后仍保持缺省。
    let prior = worker::InvokeRequest::decode(&[0x2A, 0x04, b'r', b'e', b'a', b'd'][..]).unwrap();
    assert_eq!(prior.capability, "read");
    assert_eq!(prior.subject_id, None);
    assert_eq!(prior.workspace_id, None);
}

#[test]
fn zero_version_is_distinct_from_a_missing_version() {
    let cancel = client::CancelTurn {
        state_version: Some(0),
        ..Default::default()
    };
    assert_eq!(cancel.encode_to_vec(), [0x28, 0]);
    assert_eq!(
        client::CancelTurn::decode(&[][..]).unwrap().state_version,
        None
    );
    assert_eq!(
        client::CancelTurn::decode(&[0x28, 0][..])
            .unwrap()
            .state_version,
        Some(0)
    );
}

#[test]
fn event_envelope_and_plugin_descriptor_are_generated() {
    use common::event_envelope::Event;
    let envelope = common::EventEnvelope {
        event: Some(Event::Transient(common::TransientSignal {
            stream_sequence: 3,
            ..Default::default()
        })),
    };
    let encoded = envelope.encode_to_vec();
    assert_eq!(common::EventEnvelope::decode(&*encoded).unwrap(), envelope);
    assert_eq!(
        plugin::PluginDescriptor::decode(&[][..]).unwrap().plugin_id,
        ""
    );
}

#[test]
fn generated_descriptor_is_the_checked_in_v1_registry() {
    let checked_in = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../contracts/proto/codeagent/v1/descriptor.pb",
    ))
    .unwrap();
    assert_eq!(FILE_DESCRIPTOR_SET, checked_in);
}
