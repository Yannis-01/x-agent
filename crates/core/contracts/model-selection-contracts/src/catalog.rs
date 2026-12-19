//! Shared in-process catalog projection. No configuration secrets or transport state.
use std::collections::BTreeMap;

/// A catalog entry as published by provider management.
#[derive(Debug)]
pub struct CatalogProviderRead {
    pub id: String,
    pub name: String,
    pub custom: bool,
    pub model_ids: Vec<String>,
    pub unavailable_reason: Option<&'static str>,
}

/// The disabled-provider classification kept by provider management.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeclaredUnavailable {
    Disabled,
    MissingCredential,
    MissingModel,
    Other,
}

/// A declared-but-unavailable provider row.
#[derive(Debug)]
pub struct DeclaredProviderRead {
    pub name: String,
    pub model_ids: Vec<String>,
    pub model_names: BTreeMap<String, String>,
    pub base_url: Option<String>,
    pub credential_configured: bool,
    pub read_only: bool,
    pub unavailable: DeclaredUnavailable,
}

/// A consistent catalog publication read.
#[derive(Debug)]
pub struct CatalogRead {
    pub providers: Vec<CatalogProviderRead>,
    pub defaults: BTreeMap<String, String>,
    pub declared: BTreeMap<String, DeclaredProviderRead>,
}
