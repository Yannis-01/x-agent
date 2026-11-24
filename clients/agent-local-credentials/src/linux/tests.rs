use super::*;

#[test]
fn helper_blob_encoding_round_trips_without_accepting_extra_data() {
    let blob = SecretBlob::new(vec![0xb7; MAX_MODEL_CREDENTIAL_BYTES]);
    let encoded = encode(&blob);
    assert_eq!(*decode(&encoded[..]).unwrap(), *blob);
    assert!(decode(&encoded[..11]).is_err());
    assert!(decode(&[b'a'; MAX_MODEL_CREDENTIAL_BYTES * 2 + 2]).is_err());
}
