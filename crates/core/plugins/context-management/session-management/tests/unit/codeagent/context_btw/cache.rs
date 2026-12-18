//! 旁路会话级缓存的单元测试：同一问题恢复、换问题覆盖、会话隔离与清理。
//!
//! 设计（`sr.session-btw.side-question.006` + 用例场景图）只定义「同一问题的响应被同步恢复，
//! 不重发请求」与「prepare 时清缓存」两条语义，没有 TTL 与容量概念，因此这里不测这两项。

use context_management_contracts::context::context_token_meter::NormalizedTokenUsage;

use super::*;

fn sid(value: &str) -> SessionId {
    SessionId::from(value.to_owned())
}

fn reply(text: &str) -> BtwReply {
    BtwReply {
        response: text.to_owned(),
        usage: NormalizedTokenUsage::default(),
    }
}

#[test]
fn the_same_question_restores_the_previous_reply() {
    let cache = SideQuestionCache::new();
    let session = sid("s-1");

    assert!(cache.get(&session, "问题一").is_none());
    cache.put(&session, "问题一", reply("答案一"));

    let restored = cache.get(&session, "问题一").expect("同一问题应命中");
    assert_eq!(restored.response, "答案一");
}

#[test]
fn a_new_question_replaces_the_session_entry() {
    let cache = SideQuestionCache::new();
    let session = sid("s-1");
    cache.put(&session, "问题一", reply("答案一"));

    cache.put(&session, "问题二", reply("答案二"));

    assert_eq!(cache.len(), 1_usize, "同一会话只保留最近一次问答");
    assert!(cache.get(&session, "问题一").is_none(), "旧问题不再命中");
    assert_eq!(
        cache.get(&session, "问题二").map(|reply| reply.response),
        Some("答案二".to_owned())
    );
}

#[test]
fn sessions_are_isolated() {
    let cache = SideQuestionCache::new();
    cache.put(&sid("s-1"), "问题一", reply("答案一"));

    assert!(cache.get(&sid("s-2"), "问题一").is_none());
    assert_eq!(cache.len(), 1_usize);
}

#[test]
fn forget_drops_one_session_only() {
    let cache = SideQuestionCache::new();
    cache.put(&sid("s-1"), "问题", reply("一"));
    cache.put(&sid("s-2"), "问题", reply("二"));

    cache.forget(&sid("s-1"));

    assert!(cache.get(&sid("s-1"), "问题").is_none());
    assert!(cache.get(&sid("s-2"), "问题").is_some());
}

#[test]
fn an_unused_cache_is_empty() {
    let cache = SideQuestionCache::new();

    assert!(cache.is_empty());
    assert_eq!(cache.len(), 0_usize);
}
