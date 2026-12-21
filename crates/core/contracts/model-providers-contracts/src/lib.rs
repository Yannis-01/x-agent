//! Transport DTOs of the model provider management operations owned by the
//! `model_providers` plugin: providers, their models, credentials, and
//! connectivity checks. The OpenAPI contracts and the HTTP layer reference
//! these types; the plugin implementation works through the domain ports in
//! `core-contracts`.

pub mod events;
pub mod model_defaults;
pub mod services;

pub mod requests {
    pub mod provider;
}

pub mod responses {
    pub mod provider;
}
