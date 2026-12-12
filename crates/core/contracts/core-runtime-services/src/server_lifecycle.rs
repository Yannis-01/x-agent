//! Server lifecycle events. The HTTP layer only dispatches these events and
//! collects participant results; each business crate subscribes for its own
//! reload or dispose responsibilities.
use cordis_rs::Event;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
/// Which configuration layers a reload applies to.
pub enum ReloadScope {
    /// Only the user-level layer.
    User,
    /// Only the project-level layer of the target directory.
    Project,
    /// Both the user and project layers.
    All,
}

impl ReloadScope {
    /// Returns the wire spelling of the scope (`user` / `project` / `all`).
    pub fn as_str(self) -> &'static str {
        match self {
            ReloadScope::User => "user",
            ReloadScope::Project => "project",
            ReloadScope::All => "all",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
/// The extension asset types a reload can target.
pub enum ReloadType {
    /// Skill directories.
    Skills,
    /// Prompt and slash command catalogs.
    Commands,
    /// Subagent definitions.
    Agents,
    /// The TypeScript extension runtime.
    Extensions,
    /// MCP server connections.
    Mcp,
    /// Plugin-owned assets and inventories.
    Plugins,
}

impl ReloadType {
    /// Every type in canonical dispatch order.
    pub const ALL: [ReloadType; 6] = [
        ReloadType::Skills,
        ReloadType::Commands,
        ReloadType::Agents,
        ReloadType::Extensions,
        ReloadType::Mcp,
        ReloadType::Plugins,
    ];

    /// Returns the wire spelling of the type.
    pub fn as_str(self) -> &'static str {
        match self {
            ReloadType::Skills => "skills",
            ReloadType::Commands => "commands",
            ReloadType::Agents => "agents",
            ReloadType::Extensions => "extensions",
            ReloadType::Mcp => "mcp",
            ReloadType::Plugins => "plugins",
        }
    }
}

#[derive(Clone, Debug)]
/// Asks subscribers to reload one type for one HTTP reload request.
pub struct ReloadRequested {
    /// Identifies one HTTP reload; the same id is sent for every requested type.
    pub reload_id: String,
    /// The configuration layers the reload applies to.
    pub scope: ReloadScope,
    /// The single type this dispatch asks the subscriber to reload.
    pub target: ReloadType,
    /// Target directory passed through from the request; not normalized.
    pub directory: Option<PathBuf>,
    /// Nominal workspace identifier passed through from the request.
    pub workspace: Option<String>,
}

/// Dispatched once per requested type, in canonical type order, and awaited.
/// A responder returns `Ok(None)` when it does not own `target`; business
/// failures belong in `ReloadPartResult`, not in the callback error.
impl Event for ReloadRequested {
    const NAME: &'static str = "server.reload.requested";
    type Args = ReloadRequested;
    type Output = ReloadPartResult;
}

#[derive(Clone, Debug, Default)]
/// One subscriber's reload outcome for a single `ReloadType`.
pub struct ReloadPartResult {
    /// Number of items the subscriber reloaded successfully.
    pub success: u64,
    /// Number of items the subscriber failed to reload.
    pub failed: u64,
    /// Human-readable failure details; business failures belong here.
    pub errors: Vec<String>,
}

#[derive(Clone, Debug, Default)]
/// Asks subscribers to dispose the instance scoped to a directory or workspace.
pub struct InstanceDisposeRequested {
    /// Target directory; absent only when the caller gave none and the process
    /// working directory could not be resolved.
    pub directory: Option<PathBuf>,
    /// Nominal workspace identifier; takes precedence over `directory`.
    pub workspace: Option<String>,
    /// Reserved for a future session-scoped dispose; `None` today.
    pub session_id: Option<String>,
}

/// Awaited before the HTTP handler publishes `server.instance.disposed`.
/// A responder returns `Ok(None)` when it has nothing to dispose for the target.
impl Event for InstanceDisposeRequested {
    const NAME: &'static str = "server.instance.dispose.requested";
    type Args = InstanceDisposeRequested;
    type Output = InstanceDisposePartResult;
}

#[derive(Clone, Debug, Default)]
/// One subscriber's dispose outcome for the target instance.
pub struct InstanceDisposePartResult {
    /// Sessions whose active run was aborted.
    pub aborted_sessions: u64,
    /// Sessions closed by the subscriber; the compat subscriber keeps this at 0.
    pub closed_sessions: u64,
    /// Human-readable failure details.
    pub errors: Vec<String>,
}
