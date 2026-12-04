//! Register platform login with the product command registry.

use cmdline_contracts::{CommandGroupService, CommandRegistry, CommandSpec, OptionSpec};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext};
use std::{convert::Infallible, io, sync::Arc};

/// Internal component key of the identity and credentials plugin.
pub const PLATFORM_LOGIN_GROUP_ID: &str = "identity_and_credentials.platform_login_cli";
/// Begin and wait for authorization.
pub(super) const AUTH_LOGIN: &str = "auth.login";
/// Show committed platform identity.
pub(super) const AUTH_STATUS: &str = "auth.status";
/// Clear the committed platform session.
pub(super) const AUTH_LOGOUT: &str = "auth.logout";
/// Compatibility ID for authorization.
pub(super) const PLATFORM_LOGIN_LOGIN: &str = "platform-login.login";
/// Compatibility ID for status.
pub(super) const PLATFORM_LOGIN_STATUS: &str = "platform-login.status";
/// Compatibility ID for logout.
pub(super) const PLATFORM_LOGIN_LOGOUT: &str = "platform-login.logout";

/// Registers the CLI login handler for the auth commands and their compatibility aliases.
pub struct PlatformLoginCommandGroupPlugin;

impl Plugin for PlatformLoginCommandGroupPlugin {
    type Config = Arc<CommandGroupService>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        PLATFORM_LOGIN_GROUP_ID
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none().require::<CommandRegistry>()
    }

    async fn apply(&self, ctx: PluginRunContext, backend: &Self::Input) -> io::Result<()> {
        let realm = ctx.context().new_realm::<CommandGroupService>();
        ctx.with_realm::<CommandGroupService>(realm)
            .map_err(io::Error::other)?
            .provide(backend.clone())
            .map_err(io::Error::other)?;
        let scope = ctx
            .new_resource_group("platform-login-commands")
            .map_err(io::Error::other)?;
        let commands = [
            (
                AUTH_LOGIN,
                PLATFORM_LOGIN_LOGIN,
                "login",
                "Sign in to a configured platform",
            ),
            (
                AUTH_STATUS,
                PLATFORM_LOGIN_STATUS,
                "status",
                "Show platform sign-in status",
            ),
            (
                AUTH_LOGOUT,
                PLATFORM_LOGIN_LOGOUT,
                "logout",
                "Sign out of the platform",
            ),
        ]
        .into_iter()
        .flat_map(|(auth_id, legacy_id, verb, description)| {
            [
                command(auth_id, "auth", verb, description),
                command(legacy_id, "platform-login", verb, description),
            ]
        })
        .collect();
        ctx.get::<CommandRegistry>()
            .map_err(io::Error::other)?
            .call(|registry, _| registry.register_group(&scope, commands, realm))
            .map_err(io::Error::other)?
            .map_err(io::Error::other)
    }
}

fn command(id: &str, group: &str, name: &str, description: &str) -> CommandSpec {
    let mut command = CommandSpec::subcommand(id, &[group, name], description);
    let directory_description = if group == "auth" {
        "Core data directory (defaults to the user's resident directory)"
    } else {
        "Core data directory (required)"
    };
    command.options = vec![
        OptionSpec {
            name: "data-dir".into(),
            description: directory_description.into(),
            takes_value: true,
        },
        OptionSpec {
            name: "profile".into(),
            description: "Core startup Profile".into(),
            takes_value: true,
        },
    ];
    command
}
