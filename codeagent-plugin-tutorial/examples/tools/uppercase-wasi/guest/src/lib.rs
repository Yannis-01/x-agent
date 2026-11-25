use prost::Message;

wit_bindgen::generate!({ path: "wit", world: "plugin" });

// Wire-compatible subsets of proto/codeagent/v1/worker/worker.proto.
// Prost skips the other fields; the host still sets and enforces call limits.
#[derive(Message)]
struct InvokeRequest {
    #[prost(string, tag = "1")]
    request_id: String,
    #[prost(string, tag = "5")]
    capability: String,
    #[prost(bytes = "vec", tag = "6")]
    input: Vec<u8>,
}

#[derive(Message)]
struct InvokeResponse {
    #[prost(string, tag = "1")]
    request_id: String,
    #[prost(string, tag = "2")]
    status: String,
    #[prost(bytes = "vec", tag = "3")]
    output: Vec<u8>,
    #[prost(string, tag = "6")]
    side_effect_state: String,
}

struct Uppercase;

impl Guest for Uppercase {
    fn codeagent_invoke_v1(input: Vec<u8>) -> Vec<u8> {
        let Ok(request) = InvokeRequest::decode(input.as_slice()) else {
            return rejected(String::new());
        };
        if request.request_id.is_empty() || request.capability != "uppercase" {
            return rejected(request.request_id);
        }
        let Ok(text) = std::str::from_utf8(&request.input) else {
            return rejected(request.request_id);
        };
        InvokeResponse {
            request_id: request.request_id,
            status: "completed".into(),
            output: text.to_uppercase().into_bytes(),
            side_effect_state: "None".into(),
        }
        .encode_to_vec()
    }
}

fn rejected(request_id: String) -> Vec<u8> {
    InvokeResponse {
        request_id,
        status: "failed".into(),
        output: Vec::new(),
        side_effect_state: "None".into(),
    }
    .encode_to_vec()
}

export!(Uppercase);
