//! A receipt lookup has no execution handle. Missing proof never authorizes a retry.

use context_management_contracts::session::{Message, MessageBlock};
use core_runtime_services::recovery::{TOOL_RECEIPT_META, tool_receipt};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ToolReceipt {
    Confirmed,
    Missing,
    Conflict,
}

/// A read-only snapshot bound to a single session, submission, attempt and run.
/// Each call is reconciled independently, even within a parallel tool batch.
pub(super) trait ReceiptLookup {
    fn lookup(&self, call: &str) -> ToolReceipt;
}

#[derive(Default)]
pub(super) struct SessionReceipts<'a> {
    calls: BTreeMap<&'a str, ToolReceipt>,
    ambiguous: bool,
}

impl ReceiptLookup for SessionReceipts<'_> {
    fn lookup(&self, call: &str) -> ToolReceipt {
        if self.ambiguous {
            return ToolReceipt::Conflict;
        }
        self.calls
            .get(call)
            .copied()
            .unwrap_or(ToolReceipt::Missing)
    }
}

impl<'a> SessionReceipts<'a> {
    pub(super) fn for_attempt(
        messages: &'a [Message],
        session: &str,
        sub: &str,
        attempt: u64,
        run: &str,
    ) -> Self {
        let mut snapshot = Self::default();
        let mut starts = messages.iter().enumerate().filter_map(|(i, m)| match m {
            Message::User(u) if u.head.is_persist && u.head.id.0 == sub => Some(i),
            _ => None,
        });
        let Some(start) = starts.next() else {
            return snapshot;
        };
        if starts.next().is_some() {
            snapshot.ambiguous = true;
            return snapshot;
        }
        for message in &messages[start + 1..] {
            match message {
                Message::User(_) => break,
                Message::Assistant(a) if a.head.is_persist && !a.is_api_error => {
                    for block in &a.content {
                        if let MessageBlock::ToolUse { id, .. } = block {
                            snapshot
                                .calls
                                .entry(id.as_str())
                                .and_modify(|s| *s = ToolReceipt::Conflict)
                                .or_insert(ToolReceipt::Missing);
                        }
                    }
                }
                Message::Tool(t) if t.head.is_persist => {
                    for block in &t.content {
                        let MessageBlock::ToolResult {
                            tool_use_id,
                            is_error,
                            ..
                        } = block
                        else {
                            continue;
                        };
                        let id = tool_use_id.as_str();
                        let state = snapshot.calls.entry(id).or_insert(ToolReceipt::Conflict);
                        let tag = tool_receipt(session, sub, attempt, run, id);
                        *state = if *state == ToolReceipt::Missing
                            && !*is_error
                            && t.content.len() == 1
                            && t.head
                                .meta
                                .get(TOOL_RECEIPT_META)
                                .and_then(serde_json::Value::as_str)
                                == Some(tag.as_str())
                        {
                            ToolReceipt::Confirmed
                        } else {
                            ToolReceipt::Conflict
                        };
                    }
                }
                _ => {}
            }
        }
        snapshot
    }
}
