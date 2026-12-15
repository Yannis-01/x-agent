use super::{CallArgs, Client, Data};
use crate::{ClientOptions, Transport, TransportBody, TransportError};
use bytes::Bytes;
use futures_util::future::BoxFuture;
use http::{Method, Request, Response, StatusCode, header};
use http_body_util::{BodyExt, Full};
use serde_json::{Value, json};
use std::sync::Arc;

type Handler = Arc<
    dyn Fn(Request<Bytes>) -> BoxFuture<'static, Result<Response<Bytes>, TransportError>>
        + Send
        + Sync,
>;

struct MockTransport(Handler);

impl Transport for MockTransport {
    fn send(
        &self,
        request: Request<Bytes>,
    ) -> BoxFuture<'_, Result<Response<TransportBody>, TransportError>> {
        let handler = self.0.clone();
        Box::pin(async move {
            let response = handler(request).await?;
            Ok(response.map(|body| Full::new(body).map_err(TransportError::from).boxed_unsync()))
        })
    }
}

fn json_response(status: StatusCode, body: Value) -> Response<Bytes> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Bytes::from(body.to_string()))
        .unwrap()
}

#[tokio::test]
async fn call_keeps_path_query_and_json_body_independent() {
    for mask in 0..8 {
        let has_path = mask & 1 != 0;
        let query = mask & 2 != 0;
        let body = mask & 4 != 0;
        let mut options = ClientOptions::new("http://127.0.0.1:1", "fixture", "fixture-key");
        options.fetch = Some(Arc::new(MockTransport(Arc::new(move |req| {
            Box::pin(async move {
                if req.uri().path() == "/api/v2/sdk/operations/tickets.test" {
                    return Ok(json_response(
                        StatusCode::OK,
                        json!([
                            "POST",
                            if has_path {
                                "/tickets/{project}/{id}"
                            } else {
                                "/tickets"
                            }
                        ]),
                    ));
                }
                assert_eq!(req.headers()["x-codeagent-operation-id"], "tickets.test");
                assert_eq!(
                    req.uri().path(),
                    if has_path {
                        "/api/v2/tickets/a%2Fb/42"
                    } else {
                        "/api/v2/tickets"
                    }
                );
                assert_eq!(
                    req.uri().query(),
                    query.then_some("filter%5Bactive%5D=true&tag=a&tag=b")
                );
                assert_eq!(req.body().as_ref(), if body { &b"null"[..] } else { &[] });
                Ok(json_response(StatusCode::OK, json!(true)))
            })
        }))));
        options.request_validator = Some(Arc::new(|req| {
            assert_eq!(
                req.method(),
                Method::POST,
                "discovery invoked a business validator"
            );
            Ok(())
        }));
        let client = Client::new(2, options).unwrap();
        let result: bool = client
            .call::<_, Data>(
                "tickets.test",
                CallArgs {
                    path: has_path.then(|| json!({"project":"a/b","id":42})),
                    query: query.then(|| json!({"filter":{"active":true},"tag":["a","b"]})),
                    body: body.then_some(Value::Null),
                },
            )
            .await
            .unwrap();
        assert!(result);
    }
}
