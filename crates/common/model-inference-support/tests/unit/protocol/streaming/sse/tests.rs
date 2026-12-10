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

#[test]
fn reads_large_fields_and_events_across_network_frames() {
    let mut decoder = Decoder::default();
    let payload = "x".repeat(300 * 1024);
    let long_field = format!("data: {payload}{payload}\n\n");
    let multiline = format!("data: {payload}\ndata: {payload}\n\n");
    for (wire, expected) in [
        (long_field, format!("{payload}{payload}")),
        (multiline, format!("{payload}\n{payload}")),
    ] {
        let mut frames = Vec::new();
        for chunk in wire.as_bytes().chunks(16 * 1024) {
            let mut input = Bytes::copy_from_slice(chunk);
            if let Some(frame) = decoder
                .next(&mut input, |data, _| Ok(data.to_vec()))
                .unwrap()
            {
                frames.push(frame);
            }
        }
        assert_eq!(frames, [expected.into_bytes()]);
        assert!(decoder.line.capacity() <= MAX_RETAINED_CAPACITY);
        assert!(decoder.data.capacity() <= MAX_RETAINED_CAPACITY);
        let mut next = Bytes::from_static(b"data: next\n\n");
        assert_eq!(
            decoder.next(&mut next, |data, _| Ok(data.len())),
            Ok(Some(4))
        );
    }
}
