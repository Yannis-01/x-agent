use super::*;

#[test]
fn approval_slot_is_separate_and_requires_a_loopback_endpoint() {
    let address = "127.0.0.1:8765".parse().unwrap();
    let approval = operator_slot("ApprovalToken", address).unwrap();
    let plugin = operator_slot("PluginToken", address).unwrap();
    let bootstrap = operator_slot("BrowserBootstrapToken", address).unwrap();
    let profile = operator_slot("ProfileToken", address).unwrap();
    let maintenance = operator_slot("MaintenanceToken", address).unwrap();
    assert_ne!(approval, endpoint(address).unwrap());
    assert_ne!(approval, plugin);
    assert_ne!(plugin, endpoint(address).unwrap());
    assert_ne!(bootstrap, approval);
    assert_ne!(bootstrap, plugin);
    assert_ne!(bootstrap, endpoint(address).unwrap());
    assert_ne!(maintenance, endpoint(address).unwrap());
    assert!(![&approval, &plugin, &profile, &bootstrap].contains(&&maintenance));
    assert!(![approval, plugin, bootstrap, endpoint(address).unwrap()].contains(&profile));
    assert!(profile_device_reference("192.0.2.4:8765".parse().unwrap()).is_err());
    assert!(plugin_device_reference("192.0.2.4:8765".parse().unwrap()).is_err());
    assert!(browser_bootstrap_device_reference("192.0.2.4:8765".parse().unwrap()).is_err());
}

#[test]
fn plugin_emergency_slot_is_isolated_by_purpose_and_address() {
    use crate::tests::MemoryBackend;

    let store = MemoryBackend::default();
    let address = "127.0.0.1:8765".parse().unwrap();
    let emergency = operator_slot(PLUGIN_EMERGENCY_PURPOSE, address).unwrap();
    let different_port =
        operator_slot(PLUGIN_EMERGENCY_PURPOSE, "127.0.0.1:8766".parse().unwrap()).unwrap();
    let ipv6 = operator_slot(PLUGIN_EMERGENCY_PURPOSE, "[::1]:8765".parse().unwrap()).unwrap();
    let other_slots = [
        endpoint(address).unwrap(),
        operator_slot("PluginToken", address).unwrap(),
        operator_slot("ApprovalToken", address).unwrap(),
        operator_slot("MaintenanceToken", address).unwrap(),
        operator_slot("ProfileToken", address).unwrap(),
        operator_slot("BrowserBootstrapToken", address).unwrap(),
        different_port,
        ipv6,
    ];
    assert_eq!(
        emergency,
        "CodeAgent/Operator/PluginEmergencyToken/v1/127.0.0.1:8765"
    );
    let token = "f".repeat(64);
    for slot in &other_slots {
        assert_ne!(emergency, *slot);
        write_at(&store, slot, &token, 110, 100).unwrap();
    }
    assert!(read_at(&store, &emergency, 100).unwrap().is_none());
    write_at(&store, &emergency, &token, 101, 100).unwrap();
    let renewed = "a".repeat(64);
    write_at(&store, &emergency, &renewed, 103, 101).unwrap();
    assert_eq!(
        read_at(&store, &emergency, 102).unwrap().unwrap().as_str(),
        renewed
    );
    assert!(read_at(&store, &emergency, 103).unwrap().is_none());
    // 到期只影响读取。下一实例可以覆盖测试槽，其他用途和地址不受影响。
    write_at(&store, &emergency, &renewed, 111, 104).unwrap();
    assert_eq!(
        read_at(&store, &emergency, 104).unwrap().unwrap().as_str(),
        renewed
    );
    for slot in &other_slots {
        assert_eq!(read_at(&store, slot, 104).unwrap().unwrap().as_str(), token);
    }
}

#[test]
fn plugin_emergency_public_operations_reject_unsupported_endpoints_before_touching_the_vault() {
    for endpoint in ["192.0.2.4:8765", "[2001:db8::1]:8765", "127.0.0.1:0"] {
        let address = endpoint.parse().unwrap();
        assert!(matches!(
            plugin_emergency_token(address),
            Err(CredentialError::InvalidEndpoint)
        ));
        assert!(matches!(
            save_plugin_emergency_token(address, &"a".repeat(64), 1),
            Err(CredentialError::InvalidEndpoint)
        ));
    }
}
