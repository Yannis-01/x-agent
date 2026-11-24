use super::*;

#[test]
fn preserves_existing_single_backend_pins_but_binds_both_in_a_mixed_configuration() {
    let wasi = Some([0x11; 32]);
    let worker = Some([0x22; 32]);
    assert_eq!(compose_fingerprints(None, None), None);
    assert_eq!(compose_fingerprints(wasi, None), wasi);
    assert_eq!(compose_fingerprints(None, worker), worker);
    let mixed = compose_fingerprints(wasi, worker);
    assert_ne!(mixed, wasi);
    assert_ne!(mixed, worker);
    assert_ne!(mixed, compose_fingerprints(worker, wasi));
    assert_ne!(mixed, compose_fingerprints(wasi, Some([0x33; 32])));
}
