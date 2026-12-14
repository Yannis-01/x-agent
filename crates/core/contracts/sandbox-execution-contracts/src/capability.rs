//! Which sandbox exists, which mode it runs in, and what each one can enforce.
//!
//! The facts live in data and pure functions so that adding a restriction or a
//! sandbox never requires editing a decision elsewhere.

use crate::{CommandTool, FileRestrictions, NetworkRestrictions, SandboxRunRequest};

/// One sandbox implementation the execution plugin can drive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Implementation {
    HyperShell,
    WinRestricted,
}

/// The privilege level a WinRestricted run uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// A dedicated sandbox account; needs a one-time administrator setup.
    Elevated,
    /// A restricted token of the current account; needs no setup.
    Unelevated,
}

impl std::fmt::Display for Mode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Mode::Elevated => "elevated",
            Mode::Unelevated => "unelevated",
        })
    }
}

/// A kind of restriction a caller may ask for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RestrictionKind {
    DenyRead,
    DenyWrite,
    ReadOnlyPaths,
    NetworkAllowlist,
    NetworkBlocked,
}

/// The WinRestricted mode a request runs in on this machine.
///
/// The Bash tool always runs Elevated, because Unelevated cannot start its
/// interpreter. Any other command that outlives its call runs Unelevated,
/// whatever its restrictions need, because only that mode needs no
/// administrator setup.
pub fn mode_for_request(request: &SandboxRunRequest, elevated_available: bool) -> Option<Mode> {
    if request.tool == CommandTool::Bash {
        return Some(Mode::Elevated);
    }
    if request.background {
        return Some(Mode::Unelevated);
    }
    let needed = required_mode(&request.restrictions);
    Some(if elevated_available { needed } else { Mode::Unelevated })
}

/// The mode WinRestrictedSandbox needs to start `request`'s program, when
/// only one of its modes can. `None` when either mode can start it.
pub fn start_mode(request: &SandboxRunRequest) -> Option<Mode> {
    (request.tool == CommandTool::Bash).then_some(Mode::Elevated)
}

/// The WinRestricted mode needed to enforce `restrictions`.
///
/// Unelevated cannot stop a program from reading, cannot stop it from opening
/// network connections and ignores host rules, so any of those needs Elevated.
pub fn required_mode(restrictions: &crate::Restrictions) -> Mode {
    let needs_elevated = !restrictions.filesystem.deny_read.is_empty()
        || restrictions.network.blocked
        || !restrictions.network.allowed_hosts.is_empty();
    if needs_elevated {
        Mode::Elevated
    } else {
        Mode::Unelevated
    }
}

/// The WinRestricted mode `request` needs: the mode its program can start in
/// when only one can, otherwise the mode its restrictions need.
pub fn required_mode_for_request(request: &SandboxRunRequest) -> Mode {
    match start_mode(request) {
        Some(mode) => mode,
        None => required_mode(&request.restrictions),
    }
}

/// What `implementation` can enforce when it runs in `mode`.
pub fn supported(implementation: Implementation, mode: Option<Mode>) -> &'static [RestrictionKind] {
    use RestrictionKind::*;
    match (implementation, mode) {
        // Reading follows the account's own Windows permissions.
        (Implementation::WinRestricted, Some(Mode::Unelevated) | None) => &[DenyWrite],
        (Implementation::WinRestricted, Some(Mode::Elevated)) => {
            &[DenyRead, DenyWrite, ReadOnlyPaths, NetworkAllowlist, NetworkBlocked]
        }
        // HyperShell denies or grants paths; it has no separate "deny write".
        (Implementation::HyperShell, _) => &[
            ReadOnlyPaths,
            NetworkBlocked,
        ],
    }
}

/// Every restriction `request` asks for.
pub fn requested(request: &SandboxRunRequest) -> Vec<RestrictionKind> {
    requested_in(&request.restrictions)
}

fn requested_in(restrictions: &crate::Restrictions) -> Vec<RestrictionKind> {
    use RestrictionKind::*;
    let mut kinds = Vec::new();
    let fs: &FileRestrictions = &restrictions.filesystem;
    if !fs.deny_read.is_empty() {
        kinds.push(DenyRead);
    }
    if !fs.deny_write.is_empty() {
        kinds.push(DenyWrite);
    }
    if !fs.read_only.is_empty() {
        kinds.push(ReadOnlyPaths);
    }
    let network: &NetworkRestrictions = &restrictions.network;
    if network.blocked {
        kinds.push(NetworkBlocked);
    } else if !network.allowed_hosts.is_empty() {
        kinds.push(NetworkAllowlist);
    }
    kinds
}

/// The restrictions `request` asks for that the sandbox cannot enforce.
pub fn unsupported(
    request: &SandboxRunRequest,
    implementation: Implementation,
    mode: Option<Mode>,
) -> Vec<RestrictionKind> {
    let supported = supported(implementation, mode);
    requested(request)
        .into_iter()
        .filter(|kind| !supported.contains(kind))
        .collect()
}

/// `restrictions` without the kinds in `dropped`.
pub fn without(restrictions: &crate::Restrictions, dropped: &[RestrictionKind]) -> crate::Restrictions {
    use RestrictionKind::*;
    let mut kept = restrictions.clone();
    for kind in dropped {
        match kind {
            DenyRead => kept.filesystem.deny_read.clear(),
            DenyWrite => kept.filesystem.deny_write.clear(),
            ReadOnlyPaths => kept.filesystem.read_only.clear(),
            NetworkAllowlist => kept.network.allowed_hosts.clear(),
            NetworkBlocked => kept.network.blocked = false,
        }
    }
    kept
}

/// The assessment of `request` on an implementation that would run it in
/// `mode`. `required_mode_available` says whether the mode the request needs
/// can be used; when it cannot, `mode` is the lesser mode the command gets.
pub fn assess(
    request: &SandboxRunRequest,
    implementation: Implementation,
    mode: Option<Mode>,
    required_mode_available: bool,
) -> crate::SandboxAssessment {
    crate::SandboxAssessment {
        implementation,
        required_mode: (implementation == Implementation::WinRestricted)
            .then(|| required_mode_for_request(request)),
        required_mode_available,
        unsupported: unsupported(request, implementation, mode),
    }
}
