//! The single source of truth for FlagHub attribute keys (detailed design §9.3).

/// Operating system and architecture, for example `darwin-arm64`.
pub const PLATFORM_ARCH: &str = "platform_arch";
/// Distribution package, for example `npm` or `brew`.
pub const PACKAGE_TYPE: &str = "package_type";
/// Host release version.
pub const CLI_VERSION: &str = "cli_version";
/// Application entry point.
pub const ENTRY_POINT: &str = "entry_point";
/// Enterprise account identifier.
pub const W3_ACCOUNT: &str = "w3Account";
/// Department path with a trailing slash.
pub const DEPARTMENT: &str = "department";
/// Operating system kernel version.
pub const OS_VERSION: &str = "os_version";
/// User identifier; the default hash attribute.
pub const USER_ID: &str = "userId";
/// Session identifier.
pub const SESSION_ID: &str = "session_id";
/// Client type, for example `cli` or `sdk-cli`.
pub const CLIENT_TYPE: &str = "client_type";
/// Model identifier.
pub const MODEL_ID: &str = "model_id";

/// One registered attribute name with its description.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AttributeRegistryEntry {
    /// Wire name of the attribute.
    pub name: &'static str,
    /// Human readable purpose of the attribute.
    pub description: &'static str,
}

/// The eleven attributes FlagHub may target (detailed design §9.3).
pub static ATTRIBUTE_REGISTRY: &[AttributeRegistryEntry] = &[
    AttributeRegistryEntry {
        name: PLATFORM_ARCH,
        description: "Operating system and architecture",
    },
    AttributeRegistryEntry {
        name: PACKAGE_TYPE,
        description: "Distribution package",
    },
    AttributeRegistryEntry {
        name: CLI_VERSION,
        description: "CLI release version",
    },
    AttributeRegistryEntry {
        name: ENTRY_POINT,
        description: "Application entry point",
    },
    AttributeRegistryEntry {
        name: W3_ACCOUNT,
        description: "Enterprise account",
    },
    AttributeRegistryEntry {
        name: DEPARTMENT,
        description: "Department path",
    },
    AttributeRegistryEntry {
        name: OS_VERSION,
        description: "Operating system kernel version",
    },
    AttributeRegistryEntry {
        name: USER_ID,
        description: "User identifier",
    },
    AttributeRegistryEntry {
        name: SESSION_ID,
        description: "Session identifier",
    },
    AttributeRegistryEntry {
        name: CLIENT_TYPE,
        description: "Client type",
    },
    AttributeRegistryEntry {
        name: MODEL_ID,
        description: "Model identifier",
    },
];

/// Return the registered name when `name` is one of the known attributes.
pub fn key(name: &str) -> Option<&'static str> {
    ATTRIBUTE_REGISTRY
        .iter()
        .find(|entry| entry.name == name)
        .map(|entry| entry.name)
}

/// Unknown names are a programming error and must not fail silently (detailed design §9.5).
pub fn get_attribute_key(name: &str) -> &'static str {
    // PANIC-SAFETY: the SDK design (§9.5) requires an unknown attribute name to fail loudly.
    key(name).unwrap_or_else(|| panic!("unknown FlagHub attribute: {name}"))
}
