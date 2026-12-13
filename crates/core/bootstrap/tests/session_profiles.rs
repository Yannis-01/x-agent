//! SP-31. Pinning is independent of model names, mutable session mappings and client input.
use agent_runtime_contracts::execution_and_scheduling::{
    AgentOptions, ModelRef, Prompt, RecoveryKey, RunAgentRequest,
};
use core_contracts::SessionId;
use core_runtime_services::{
    http_server::RequestPrincipal,
    llm::{
        profiles::{PROFILE_IDENTITY, SessionProfile, SessionProfiles, with_profile},
        with_model_route_principal,
    },
    recovery::with_claim,
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

fn request() -> RunAgentRequest {
    RunAgentRequest::new(
        SessionId::new("shared"),
        Prompt::text("input"),
        AgentOptions::new("agent".into(), "assistant"),
    )
}

fn profile(identity: &str) -> Arc<SessionProfile> {
    let catalog = codeagent_plugin_cac_llm::model_catalog(
        core_contracts::ModelRef {
            provider_id: Some("provider".into()),
            model_id: "same-model".into(),
        },
        Vec::new(),
        Default::default(),
    );
    Arc::new(SessionProfile {
        identity: identity.into(),
        owner: Some("alice".into()),
        catalog: Some(Arc::new(catalog)),
        model: ModelRef::new("provider", "same-model"),
    })
}

fn bindings(rotated: Arc<AtomicBool>) -> SessionProfiles {
    SessionProfiles::new(
        ["shared".into()].into(),
        [
            ("a@1".into(), profile("a@1")),
            ("a@2".into(), profile("a@2")),
        ]
        .into(),
        move |_| {
            Some(
                if rotated.load(Ordering::Acquire) {
                    "a@2"
                } else {
                    "a@1"
                }
                .into(),
            )
        },
    )
}

#[tokio::test]
async fn recovery_never_adopts_another_generation_or_an_unbound_request() {
    let rotated = Arc::new(AtomicBool::new(false));
    let profiles = bindings(rotated.clone());
    with_model_route_principal(Some(RequestPrincipal::Launcher), async {
        let mut saved = request();
        profiles.bind_request(&mut saved).unwrap();
        let claim = RecoveryKey {
            session_id: saved.session_id.clone(),
            submission_id: "submission".into(),
            attempt: 1,
        };
        with_claim(claim, async {
            assert!(profiles.bind_request(&mut request()).is_err());
            profiles.bind_request(&mut saved).unwrap();
            rotated.store(true, Ordering::Release);
            assert!(profiles.bind_request(&mut saved).is_err());
            saved.session_id = "unprotected".into();
            assert!(profiles.bind_request(&mut saved).is_err());
        })
        .await;
    })
    .await;
}

#[tokio::test]
async fn running_catalog_is_pinned_across_reassignment_and_owner_checks_are_repeated() {
    let rotated = Arc::new(AtomicBool::new(false));
    let profiles = bindings(rotated.clone());
    assert!(profiles.bind_request(&mut request()).is_err());
    let device = |owner: &str| {
        Some(RequestPrincipal::Device {
            owner_id: owner.into(),
        })
    };
    with_model_route_principal(device("alice"), async {
        let mut initial = request();
        profiles.bind_request(&mut initial).unwrap();
        assert_eq!(initial.agent_options.extras[PROFILE_IDENTITY], "a@1");
        assert!(profiles.catalog_for("shared").is_err());
        with_profile(Some(("shared".into(), "a@1".into())), async {
            let first = profiles.catalog_for("shared").unwrap().unwrap();
            rotated.store(true, Ordering::Release);
            let mut next = request();
            profiles.bind_request(&mut next).unwrap();
            assert_eq!(next.agent_options.extras[PROFILE_IDENTITY], "a@2");
            assert!(std::ptr::eq(
                first,
                profiles.catalog_for("shared").unwrap().unwrap()
            ));
            with_profile(Some(("shared".into(), "a@2".into())), async {
                assert!(!std::ptr::eq(
                    first,
                    profiles.catalog_for("shared").unwrap().unwrap()
                ));
            })
            .await;
            with_model_route_principal(device("bob"), async {
                assert!(profiles.bind_request(&mut request()).is_err());
                assert!(profiles.catalog_for("shared").is_err());
            })
            .await;
        })
        .await;
    })
    .await;
}
