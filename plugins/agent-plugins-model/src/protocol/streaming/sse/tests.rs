use super::*;

#[test]
fn handles_multiline_fields_and_split_crlf_and_utf8() {
    let mut decoder = Decoder::default();
    let mut frames = Vec::new();
    let mut receive = |value: &[u8], error: bool| {
        assert!(!error);
        frames.push(String::from_utf8(value.to_vec()).unwrap());
        Ok(ControlFlow::Continue(()))
    };
    let bytes = "\u{feff}: ignored\r\ndata: {\"text\":\r\ndata: \"你好\"}\r\n\r\ndata: [DONE]\r\r";
    for byte in bytes.as_bytes() {
        assert!(
            decoder
                .push(std::slice::from_ref(byte), &mut receive)
                .unwrap()
                .is_continue()
        );
    }
    assert_eq!(frames, ["{\"text\":\n\"你好\"}", "[DONE]"]);
}
