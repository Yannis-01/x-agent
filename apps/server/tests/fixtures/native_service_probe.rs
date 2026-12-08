//! Loopback HTTP probes for native service acceptance with the real system credential store.

use codeagent_sdk::{ClientOptions, Directory, v1, v2};
use http::{Method, StatusCode};
use http_body_util::BodyExt;
use serde_json::json;
use std::{env, io, net::SocketAddr, path::Path, time::Duration};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = env::args().skip(1).collect();
    let [address, directory, command @ ..] = args.as_slice() else {
        return Err(
            io::Error::other("expected the fixture address, directory and operation").into(),
        );
    };
    let address: SocketAddr = address.parse()?;
    if !address.ip().is_loopback() || !Path::new(directory).is_absolute() {
        return Err(
            io::Error::other("expected a loopback address and absolute fixture directory").into(),
        );
    }

    let (version, method, path, body, expected) = match command {
        [group, action] if group == "server" && action == "status" => {
            (1, Method::GET, "/status".into(), None, StatusCode::OK)
        }
        [group, action] if group == "credential" && action == "logout" => (
            1,
            Method::POST,
            "/auth/logout".into(),
            Some(json!({})),
            StatusCode::NO_CONTENT,
        ),
        [group, action, title] if group == "session" && action == "create" => (
            2,
            Method::POST,
            "/session".into(),
            Some(json!({"title": title})),
            StatusCode::OK,
        ),
        [group, action, id]
            if group == "session"
                && action == "get"
                && !id.is_empty()
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-') =>
        {
            (
                2,
                Method::GET,
                format!("/session/{id}"),
                None,
                StatusCode::OK,
            )
        }
        _ => return Err(io::Error::other("unknown native service probe").into()),
    };

    let token = agent_local_credentials::client_token(address)?
        .ok_or_else(|| io::Error::other("managed service credential is missing"))?;
    let mut options = ClientOptions::new(
        format!("http://{address}"),
        "native-service-probe",
        "fixture",
    );
    options.auth_token = Some(token.as_str().to_owned());
    options.timeout = Some(Duration::from_secs(15));
    options.directory = Some(Directory::Fixed(directory.to_owned()));
    let client = if version == 1 {
        v1::create_code_agent_client_fetch(options).await?
    } else {
        v2::create_code_agent_client_fetch(options).await?
    };
    let response = client
        .request(method, &path, None, body.as_ref(), None)
        .await?;
    if response.status() != expected {
        return Err(
            io::Error::other(format!("fixture API returned HTTP {}", response.status())).into(),
        );
    }
    if expected != StatusCode::NO_CONTENT {
        let body = response
            .into_body()
            .collect()
            .await
            .map_err(|_| io::Error::other("fixture API response could not be read"))?
            .to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&body)?;
        println!("{json}");
    }
    Ok(())
}
