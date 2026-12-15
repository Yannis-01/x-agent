//! One client entry with explicit ownership. Legacy launcher APIs still own a child.
use crate::{
    ClientOptions, LaunchError, ResidentError, ResidentOptions, ServerHandle, ServerOptions, v2,
};
use std::io;

/// Choose the process owner before opening a connection.
pub enum ConnectionMode {
    /// Discover the existing host or start one under its lifecycle lock.
    Shared(ResidentOptions),
    /// Connect to the caller's endpoint without ever launching a local service.
    Attach(ClientOptions),
    /// Start a private child in a new run directory under the requested config root.
    Standalone(ServerOptions),
}

impl Default for ConnectionMode {
    fn default() -> Self {
        Self::Shared(ResidentOptions::default())
    }
}

/// Only a private connection can own a server handle.
pub struct Connection {
    /// Authenticated API for this connection.
    pub client: v2::Client,
    child: Option<ServerHandle>,
}

impl Connection {
    /// Disconnect the client, also closing a private child if one was started.
    pub async fn close(self) -> Result<(), LaunchError> {
        drop(self.client);
        if let Some(server) = self.child {
            // Standalone close must observe process exit and lock release.
            server.stop_child(true).await?;
        }
        Ok(())
    }
}

/// Error preserving the selected mode's failure without fallback.
#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    #[error(transparent)]
    Shared(#[from] ResidentError),
    #[error(transparent)]
    Standalone(#[from] LaunchError),
    #[error(transparent)]
    Attach(#[from] crate::SdkError),
    #[error(transparent)]
    Directory(#[from] io::Error),
}

/// Connect with the default local shared policy.
pub async fn connect() -> Result<Connection, ConnectError> {
    connect_with(ConnectionMode::default()).await
}

/// Open one v2 connection. An explicit endpoint never falls back to another host.
pub async fn connect_with(mode: ConnectionMode) -> Result<Connection, ConnectError> {
    match mode {
        ConnectionMode::Shared(options) => Ok(Connection {
            client: crate::connect_or_start_resident_with_options(options).await?,
            child: None,
        }),
        ConnectionMode::Attach(options) => Ok(Connection {
            client: v2::create_code_agent_client(options).await?,
            child: None,
        }),
        ConnectionMode::Standalone(mut options) => {
            options
                .credentials
                .get_or_insert_with(|| crate::ClientCredentials {
                    app_id: crate::sdk_app_id(),
                    api_key: crate::sdk_api_key(),
                });
            let root = options.config_dir.clone();
            options.config_dir = tokio::task::spawn_blocking(move || {
                let runs = root.join("runs");
                std::fs::create_dir_all(&runs)?;
                let runs = runs.canonicalize()?;
                let directory = tempfile::Builder::new().prefix("sdk-").tempdir_in(runs)?;
                // An SDK may leave session data or unknown side effects behind.
                Ok::<_, io::Error>(directory.keep())
            })
            .await
            .map_err(io::Error::other)??;
            let agent = crate::create_code_agent(options).await?;
            Ok(Connection {
                client: agent.client,
                child: Some(agent.server),
            })
        }
    }
}
