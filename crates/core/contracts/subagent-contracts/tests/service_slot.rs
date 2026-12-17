//! 两个服务槽的形状与名字。

use std::sync::Arc;

use cordis_rs::Service;
use subagent_contracts::subagent::{Subagent, SubagentMetadataStore};
use subagent_contracts::{SubagentMetadataService, SubagentService};

/// 用字段形状钉住两个槽的构造面：字段类型或名字变了这里编译失败。
fn slot_shape(
    subagent: Arc<dyn Subagent>,
    metadata_store: Arc<dyn SubagentMetadataStore>,
) -> (SubagentService, SubagentMetadataService) {
    (
        SubagentService { subagent },
        SubagentMetadataService { metadata_store },
    )
}

#[test]
fn service_names_are_stable() {
    assert_eq!(SubagentService::NAME, "codeagent.agent.subagent");
    assert_eq!(
        SubagentMetadataService::NAME,
        "codeagent.agent.subagent-metadata"
    );
    // 引用一次构造面函数，钉住字段形状（未调用的私有函数只给编译器看）。
    let _ = slot_shape
        as fn(
            Arc<dyn Subagent>,
            Arc<dyn SubagentMetadataStore>,
        ) -> (SubagentService, SubagentMetadataService);
}
