use super::*;

#[test]
fn handles_multiline_fields_and_split_crlf_and_utf8() {
    let mut decoder = Decoder::default();
    let mut frames = Vec::new();
    let receive = |value: &[u8], error: bool| {
        assert!(!error);
        Ok(String::from_utf8(value.to_vec()).unwrap())
    };
    let bytes = "\u{feff}: ignored\r\ndata: {\"text\":\r\ndata: \"你好\"}\r\n\r\ndata: [DONE]\r\r";
    for byte in bytes.as_bytes() {
        let mut input = Bytes::copy_from_slice(std::slice::from_ref(byte));
        if let Some(event) = decoder.next(&mut input, receive).unwrap() {
            frames.push(event);
        }
    }
    assert_eq!(frames, ["{\"text\":\n\"你好\"}", "[DONE]"]);
}

#[test]
fn retains_unread_events_from_the_same_network_frame() {
    let mut decoder = Decoder::default();
    let mut bytes = Bytes::from_static(b"data: first\n\ndata: second\n\n");
    let receive = |value: &[u8], _| Ok(String::from_utf8(value.to_vec()).unwrap());
    assert_eq!(
        decoder.next(&mut bytes, receive).unwrap().as_deref(),
        Some("first")
    );
    assert_eq!(
        decoder.next(&mut bytes, receive).unwrap().as_deref(),
        Some("second")
    );
    assert_eq!(decoder.next(&mut bytes, receive).unwrap(), None);
}
