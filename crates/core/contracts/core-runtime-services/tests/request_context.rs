use axum::http::Extensions;
use core_runtime_services::{
    http_server::{NativeResidentClient, RequestContext, RequestPrincipal},
    llm::{can_resolve_local_project, model_route_principal, with_model_route_principal},
};

#[tokio::test]
async fn verified_source_survives_task_and_blocking_handoffs_without_leaking() {
    let mut extensions = Extensions::new();
    extensions.insert(NativeResidentClient);
    assert!(RequestContext::from_extensions(&extensions).is_none());
    let caller = RequestPrincipal::Device {
        owner_id: "local-user".into(),
    };
    extensions.insert(caller.clone());
    let native = RequestContext::from_extensions(&extensions).unwrap();
    extensions.remove::<NativeResidentClient>();
    let ordinary = RequestContext::from_extensions(&extensions).unwrap();
    assert_eq!(ordinary.principal(), native.principal());
    assert_ne!(ordinary, native);

    RequestContext::scope(Some(native), async {
        let captured = RequestContext::current();
        tokio::spawn(RequestContext::scope(captured, async move {
            assert_eq!(model_route_principal(), Some(caller));
            let context = RequestContext::current();
            tokio::task::spawn_blocking(move || {
                RequestContext::sync_scope(context, || {
                    assert!(can_resolve_local_project(Some("local-user")));
                    assert!(!can_resolve_local_project(Some("other")));
                });
                assert!(RequestContext::current().is_none());
            })
            .await
            .unwrap();
        }))
        .await
        .unwrap();
        RequestContext::scope(Some(ordinary), async {
            assert!(!can_resolve_local_project(Some("local-user")));
        })
        .await;
        assert!(can_resolve_local_project(Some("local-user")));
    })
    .await;
    assert!(RequestContext::current().is_none());
}

#[tokio::test]
async fn principal_only_calls_never_inherit_native_or_launcher_authority() {
    with_model_route_principal(Some(RequestPrincipal::Launcher), async {
        assert!(can_resolve_local_project(None));
        let device = RequestPrincipal::Device {
            owner_id: "local-user".into(),
        };
        with_model_route_principal(Some(device), async {
            assert!(!can_resolve_local_project(None));
            assert!(!can_resolve_local_project(Some("local-user")));
        })
        .await;
        with_model_route_principal(None, async {
            assert!(RequestContext::current().is_none());
            assert!(!can_resolve_local_project(None));
        })
        .await;
        assert_eq!(model_route_principal(), Some(RequestPrincipal::Launcher));
    })
    .await;
}
