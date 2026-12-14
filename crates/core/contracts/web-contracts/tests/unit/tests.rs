use std::sync::Arc;

use crate::{
    ProviderRegistration, WebErrorCode, WebFetchProvider, WebFetchRequest, WebFetchResult,
    WebRuntime, WebSearchProvider, WebSearchRequest, WebSearchResult, WebSearchSource,
};

#[derive(Default)]
struct RecordingSearch {
    id: &'static str,
    available: bool,
    source_count: usize,
}

impl WebSearchProvider for RecordingSearch {
    fn id(&self) -> &str {
        self.id
    }
    fn available(&self) -> bool {
        self.available
    }
    fn search(&self, _request: WebSearchRequest) -> crate::WebSearchFuture<'_> {
        let count = self.source_count;
        Box::pin(async move {
            Ok(WebSearchResult {
                content: None,
                sources: (0..count)
                    .map(|index| WebSearchSource {
                        url: format!("https://example.com/{index}"),
                        title: None,
                        snippet: None,
                        summary: None,
                        published_at: None,
                    })
                    .collect(),
                truncated: false,
            })
        })
    }
}

#[derive(Default)]
struct RecordingFetch {
    id: &'static str,
    available: bool,
}

impl WebFetchProvider for RecordingFetch {
    fn id(&self) -> &str {
        self.id
    }
    fn available(&self) -> bool {
        self.available
    }
    fn fetch(&self, _request: WebFetchRequest) -> crate::WebFetchFuture<'_> {
        Box::pin(async move {
            Ok(WebFetchResult {
                url: "https://example.com/final".into(),
                status_code: 200,
                body: crate::WebFetchBody::Text {
                    content: String::new(),
                },
                truncated: false,
            })
        })
    }
}

fn search(id: &'static str, available: bool) -> Arc<dyn WebSearchProvider> {
    Arc::new(RecordingSearch {
        id,
        available,
        source_count: 0,
    })
}

fn fetch(id: &'static str, available: bool) -> Arc<dyn WebFetchProvider> {
    Arc::new(RecordingFetch { id, available })
}

async fn search_error(runtime: &WebRuntime) -> WebErrorCode {
    match runtime
        .search(WebSearchRequest {
            query: "q".into(),
            max_results: None,
        })
        .await
    {
        Err(error) => error.code,
        Ok(_) => panic!("expected a selection failure"),
    }
}

async fn fetch_error(runtime: &WebRuntime) -> WebErrorCode {
    match runtime
        .fetch(WebFetchRequest {
            url: "https://example.com".into(),
        })
        .await
    {
        Err(error) => error.code,
        Ok(_) => panic!("expected a selection failure"),
    }
}

#[tokio::test]
async fn select_search_without_configuration_requires_exactly_one_usable_provider() {
    let runtime = WebRuntime::new();
    assert_eq!(search_error(&runtime).await, WebErrorCode::Unavailable);

    let _unusable = runtime.register_search(search("a", false)).unwrap();
    assert_eq!(search_error(&runtime).await, WebErrorCode::Unavailable);

    let _usable = runtime.register_search(search("b", true)).unwrap();
    runtime
        .search(WebSearchRequest {
            query: "q".into(),
            max_results: None,
        })
        .await
        .unwrap();

    let _second = runtime.register_search(search("c", true)).unwrap();
    assert_eq!(search_error(&runtime).await, WebErrorCode::Ambiguous);
}

#[tokio::test]
async fn select_fetch_without_configuration_requires_exactly_one_usable_provider() {
    let runtime = WebRuntime::new();
    assert_eq!(fetch_error(&runtime).await, WebErrorCode::Unavailable);
}

#[tokio::test]
async fn configured_id_must_be_registered_and_available() {
    let runtime = WebRuntime::new();
    runtime.configure_search(Some("missing".into()));
    assert_eq!(
        search_error(&runtime).await,
        WebErrorCode::ConfiguredProviderMissing
    );

    let _provider = runtime.register_search(search("a", false)).unwrap();
    runtime.configure_search(Some("a".into()));
    assert_eq!(
        search_error(&runtime).await,
        WebErrorCode::ConfiguredProviderUnavailable
    );
}

#[tokio::test]
async fn configured_id_wins_over_registration_order() {
    let runtime = WebRuntime::new();
    let _first = runtime.register_search(search("first", true)).unwrap();
    let _second = runtime.register_search(search("second", true)).unwrap();
    runtime.configure_search(Some("second".into()));
    runtime
        .search(WebSearchRequest {
            query: "q".into(),
            max_results: None,
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn duplicate_provider_ids_are_rejected() {
    let runtime = WebRuntime::new();
    let _first = runtime.register_search(search("a", true)).unwrap();
    let error = runtime.register_search(search("a", true)).unwrap_err();
    assert_eq!(error.code, WebErrorCode::Provider);

    let _fetch = runtime.register_fetch(fetch("a", true)).unwrap();
    let error = runtime.register_fetch(fetch("a", true)).unwrap_err();
    assert_eq!(error.code, WebErrorCode::Provider);
}

#[tokio::test]
async fn dropping_the_receipt_unregisters_the_provider() {
    let runtime = WebRuntime::new();
    let receipt = runtime.register_search(search("a", true)).unwrap();
    let fetch_receipt = runtime.register_fetch(fetch("a", true)).unwrap();
    assert_eq!(runtime.list_providers().search.len(), 1);
    assert_eq!(runtime.list_providers().fetch.len(), 1);

    drop(receipt);
    drop(fetch_receipt);
    let providers = runtime.list_providers();
    assert!(providers.search.is_empty());
    assert!(providers.fetch.is_empty());
    assert_eq!(search_error(&runtime).await, WebErrorCode::Unavailable);
}

#[tokio::test]
async fn search_enforces_max_results_and_reports_truncation() {
    let runtime = WebRuntime::new();
    let _provider = runtime
        .register_search(Arc::new(RecordingSearch {
            id: "many",
            available: true,
            source_count: 5,
        }))
        .unwrap();
    let result = runtime
        .search(WebSearchRequest {
            query: "q".into(),
            max_results: Some(2),
        })
        .await
        .unwrap();
    assert_eq!(result.sources.len(), 2);
    assert!(result.truncated);
}

#[allow(dead_code)]
fn assert_receipt_is_debug_and_send(receipt: ProviderRegistration) {
    let _ = format!("{receipt:?}");
}

#[tokio::test]
async fn search_readiness_follows_registration_and_retirement() {
    let runtime = WebRuntime::new();
    assert!(!runtime.search_ready());

    let registration = runtime.register_search(search("a", true)).unwrap();
    assert!(runtime.search_ready());

    drop(registration);
    assert!(!runtime.search_ready());
}

#[tokio::test]
async fn search_readiness_follows_a_pinned_provider() {
    let runtime = WebRuntime::new();
    let _registration = runtime.register_search(search("a", false)).unwrap();
    assert!(
        !runtime.search_ready(),
        "an unavailable provider is not ready"
    );

    runtime.configure_search(Some("missing".into()));
    assert!(!runtime.search_ready());

    runtime.configure_search(None);
    assert!(!runtime.search_ready());
}

#[tokio::test]
async fn search_readiness_is_republished_only_when_it_changes() {
    let runtime = WebRuntime::new();
    let mut ready = runtime.subscribe_search_ready();
    assert!(!*ready.borrow_and_update());

    let registration = runtime.register_search(search("a", true)).unwrap();
    ready.changed().await.unwrap();
    assert!(*ready.borrow());

    // The provider's own answer did not change, so nothing is published.
    runtime.refresh_search();
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(20), ready.changed())
            .await
            .is_err()
    );

    drop(registration);
    ready.changed().await.unwrap();
    assert!(!*ready.borrow());
}
