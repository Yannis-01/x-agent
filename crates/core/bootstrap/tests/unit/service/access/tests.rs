use super::*;
use axum::http::HeaderMap;
use codeagent_plugin_configuration_and_feature_flags::RateLimit;

fn credentials(token: &'static str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(header::AUTHORIZATION, token.parse().unwrap());
    headers
}

#[test]
fn upgraded_connection_rechecks_access_and_uses_the_shared_write_bucket() {
    let (stop, signal) = watch::channel(false);
    let access = LocalAccess::new(
        "127.0.0.1:8765".parse().unwrap(),
        ServerState::with_auth_token("secret"),
        TokenBucket::new(&RateLimit {
            token_bucket_capacity: 1,
            token_bucket_refill_per_second: 1,
        })
        .unwrap(),
        false,
        Arc::new(tempfile::tempfile().unwrap()),
        signal,
    );
    let valid = credentials("Bearer secret");
    assert_eq!(
        access
            .authorize_ws_write(&credentials("Bearer wrong"), "s")
            .err()
            .unwrap()
            .0,
        StatusCode::UNAUTHORIZED
    );
    assert!(access.authorize_ws_write(&valid, "s").is_ok());
    let (status, issue) = access
        .clone()
        .authorize_ws_write(&valid, "s")
        .err()
        .unwrap();
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(issue.retry_after, Some(1));
    stop.send(true).unwrap();
    assert_eq!(
        access.authorize_ws_write(&valid, "s").err().unwrap().0,
        StatusCode::SERVICE_UNAVAILABLE
    );
}

#[tokio::test]
async fn draining_waits_for_admitted_socket_and_emergency_writes() {
    let (_stop, signal) = watch::channel(false);
    let access = LocalAccess::new(
        "127.0.0.1:8765".parse().unwrap(),
        ServerState::with_auth_token("secret"),
        TokenBucket::new(&RateLimit::default()).unwrap(),
        false,
        Arc::new(tempfile::tempfile().unwrap()),
        signal,
    );
    let valid = credentials("Bearer secret");
    let Ok(admitted) = access.authorize_ws_write(&valid, "s") else {
        panic!("first WebSocket command should be admitted");
    };
    let service_access = access.clone();
    let other_admitted = access.admit_emergency_write().unwrap();
    let drain = service_access.drain_detached_writes();
    tokio::pin!(drain);
    assert!(futures_util::poll!(&mut drain).is_pending());
    let rejected = access.authorize_ws_write(&valid, "s").err().unwrap();
    assert_eq!(rejected.0, StatusCode::SERVICE_UNAVAILABLE);
    assert!(access.admit_emergency_write().is_none());
    drop(admitted);
    assert!(futures_util::poll!(&mut drain).is_pending());
    drop(other_admitted);
    tokio::time::timeout(std::time::Duration::from_secs(1), drain)
        .await
        .unwrap();
}

#[tokio::test]
async fn upgraded_connections_use_selected_ownership_and_never_fall_back_after_retirement() {
    use crate::service::builtin_runtime::BuiltinRuntime;
    use crate::session_projection::{SessionProjectionPlugin, SessionProjectionService};
    use cordis_rs::Service;
    use core_contracts::{SessionProjection, SessionProjectionError, SessionProjectionReader};

    struct Visibility;

    impl SessionProjectionReader for Visibility {
        fn session_visible(
            &self,
            session: &str,
            owner: Option<&str>,
        ) -> Result<bool, SessionProjectionError> {
            assert_eq!(owner, None);
            Ok(session == "selected")
        }

        fn turn_owned(&self, _: &str, _: &str) -> Result<bool, SessionProjectionError> {
            unreachable!("订阅资格只需要 Session 可见性")
        }

        fn read_session_projection(
            &self,
            _: &str,
            _: Option<&str>,
            _: &str,
        ) -> Result<Option<SessionProjection>, SessionProjectionError> {
            unreachable!("资格校验不生成快照")
        }
    }

    let mut runtime = BuiltinRuntime::new();
    let selected = runtime
        .mount_service::<_, SessionProjectionService>(SessionProjectionPlugin, Arc::new(Visibility))
        .await
        .unwrap();
    let store =
        codeagent_plugin_session_management::storage::SqliteStore::open_in_memory().unwrap();
    store.create_legacy_local_session("sqlite-only").unwrap();
    let mut state = ServerState::with_storage(store);
    state.auth_token = Some("secret".into());
    state.bind_session_projection(selected);
    let (_stop, signal) = watch::channel(false);
    let access = LocalAccess::new(
        "127.0.0.1:8765".parse().unwrap(),
        state,
        TokenBucket::new(&RateLimit::default()).unwrap(),
        false,
        Arc::new(tempfile::tempfile().unwrap()),
        signal,
    );
    let bearer = credentials("Bearer secret");
    assert!(access.authorize_ws_read(&bearer, "selected").is_ok());
    assert!(access.authorize_ws_read(&bearer, "sqlite-only").is_err());
    runtime
        .unmount(&SessionProjectionService::NAME.into())
        .await
        .unwrap();
    assert!(access.authorize_ws_read(&bearer, "selected").is_err());
    assert!(access.authorize_ws_read(&bearer, "sqlite-only").is_err());
}
