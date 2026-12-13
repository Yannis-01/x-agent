use cac_llm_contracts::{
    ModelBlockEvent, ModelChunkEvent, ModelChunkView, ModelRequestBeforeEvent,
    ModelRequestFailedEvent, ModelRequestFinishedEvent, ModelRequestRetriedEvent,
    ModelRequestStartedEvent, ModelUsageEvent,
};
use cordis_rs::Event;
use model_access_contracts::inference::{Chunk, ContentBlock, ModelUsage};

#[test]
fn hook_events_keep_their_published_names() {
    assert_eq!(ModelRequestBeforeEvent::NAME, "pre/model-request");
    assert_eq!(ModelRequestStartedEvent::NAME, "model-request/started");
    assert_eq!(ModelRequestRetriedEvent::NAME, "model-request/retried");
    assert_eq!(ModelChunkEvent::NAME, "model-chunk/received");
    assert_eq!(ModelBlockEvent::NAME, "model-block/completed");
    assert_eq!(ModelUsageEvent::NAME, "model-usage/updated");
    assert_eq!(ModelRequestFinishedEvent::NAME, "post/model-request");
    assert_eq!(ModelRequestFailedEvent::NAME, "model-request/failed");
}

#[test]
fn chunk_view_round_trips_content_and_usage() {
    let text = Chunk::TextDelta {
        block_index: 3,
        text: "hello".into(),
    };
    let view = ModelChunkView::from_chunk(&text).expect("content chunk");
    assert!(matches!(view.into_chunk(), Chunk::TextDelta { text, .. } if text == "hello"));

    let block = Chunk::BlockCompleted {
        block_index: 1,
        block: ContentBlock::Text {
            text: "done".into(),
            citations: None,
            cache_control: None,
        },
    };
    let view = ModelChunkView::from_chunk(&block).expect("completed block");
    assert!(view.completed_block().is_some());
    assert!(matches!(
        view.into_chunk(),
        Chunk::BlockCompleted {
            block: ContentBlock::Text { text, .. },
            ..
        } if text == "done"
    ));

    let usage = Chunk::Usage(ModelUsage {
        input_tokens: 3,
        output_tokens: 2,
        cached_input_tokens: 1,
        cost_micros: 0,
    });
    let view = ModelChunkView::from_chunk(&usage).expect("usage");
    assert_eq!(view.usage().map(|usage| usage.input_tokens), Some(3));
    assert!(matches!(
        view.into_chunk(),
        Chunk::Usage(usage) if usage.input_tokens == 3
    ));
}
