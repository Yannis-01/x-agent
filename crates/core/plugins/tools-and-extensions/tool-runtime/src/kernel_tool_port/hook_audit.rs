//! Per-tool hook classification for the AgentKernel auto-execution path
//! (adapters_and_migration.md 3.3).
//!
//! The target split moves permission-bearing Before/Ask decisions into
//! PolicyService and keeps only side-effect-free preparation in ToolPort. The
//! existing ToolGateway invoke still runs the registered Before/Ask/Guards
//! waterfall, so a tool may enter the kernel auto-execution path only when its
//! hooks are audited as absent or side-effect-free. Every other disposition —
//! including hooks that belong to PolicyService but whose invoke-path split has
//! not landed yet — fails closed. An unclassified tool is never auto-executed.
//!
//! The audit table is trusted assembly data; it is never inferred from a tool
//! name or from model input.

use std::collections::BTreeMap;

use tool_execution_contracts::ToolName;

/// Audited disposition of one hook family of a tool.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HookDisposition {
    /// No such hook is registered for this tool.
    Absent,
    /// The hook is registered and declared side-effect-free; it may run during
    /// preparation or as a read-only guard without granting permission.
    SideEffectFree,
    /// The hook carries a permission decision that belongs to PolicyService.
    /// The invoke-path split has not landed, so the tool fails closed until the
    /// decision is migrated and the runtime waterfall no longer re-runs it.
    MigratedToPolicy,
    /// The hook is post-execution output governance handled by After.
    MigratedToAfter,
    /// The hook has side effects that are not yet migrated.
    SideEffecting,
    /// The hook has not been audited; fail closed.
    Unclassified,
}

impl HookDisposition {
    /// Whether this disposition is safe for the side-effect-free prepare half
    /// and the permit-gated execute half without re-running a permission
    /// decision inside invoke.
    const fn is_pure(self) -> bool {
        matches!(self, Self::Absent | Self::SideEffectFree)
    }
}

/// Audited Before/Ask/Guards classification of one tool.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ToolHookClassification {
    /// Before waterfall disposition.
    pub before: HookDisposition,
    /// Ask (approval) disposition.
    pub ask: HookDisposition,
    /// Guards disposition.
    pub guards: HookDisposition,
}

impl ToolHookClassification {
    /// A classification that declares every hook family absent or pure.
    pub const fn pure() -> Self {
        Self {
            before: HookDisposition::Absent,
            ask: HookDisposition::Absent,
            guards: HookDisposition::Absent,
        }
    }

    /// Whether the tool may enter the kernel auto-execution path. Only fully
    /// side-effect-free Before/Ask/Guards qualify; permission-bearing or
    /// unclassified hooks fail closed (adapters_and_migration.md 3.3).
    pub const fn is_auto_executable(&self) -> bool {
        self.before.is_pure() && self.ask.is_pure() && self.guards.is_pure()
    }
}

/// Trusted per-tool hook audit table. Tools absent from the table are
/// unclassified and fail closed.
#[derive(Clone, Debug, Default)]
pub struct ToolHookAudit {
    entries: BTreeMap<ToolName, ToolHookClassification>,
}

impl ToolHookAudit {
    /// An empty audit: every tool fails closed until explicitly classified.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers the audited classification of one tool.
    pub fn classify(mut self, tool: ToolName, classification: ToolHookClassification) -> Self {
        self.entries.insert(tool, classification);
        self
    }

    /// Looks up the audited classification of one tool, if any.
    pub fn get(&self, tool: &ToolName) -> Option<&ToolHookClassification> {
        self.entries.get(tool)
    }

    /// Whether the tool is explicitly classified and eligible for the kernel
    /// auto-execution path. An unclassified or non-pure tool is never eligible.
    pub fn is_auto_executable(&self, tool: &ToolName) -> bool {
        self.entries
            .get(tool)
            .is_some_and(ToolHookClassification::is_auto_executable)
    }
}
