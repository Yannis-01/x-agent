//! Implementation-only generated module ABI; plugin authors never import this.
use cordis_rs::{
    Plugin, PreparedPlugin,
    loader::{LiveEntrySnapshot, LiveLoader, PreparedModule},
};
use std::{
    any::TypeId,
    hash::{Hash, Hasher},
};

pub type Prepared = PreparedModule;
pub type Factory = fn(&str) -> Result<Prepared, String>;
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Header {
    pub version: u32,
    pub bytes: u32,
    pub build: [u8; 32],
    pub runtime: usize,
    pub types: u64,
    pub factory: usize,
}
pub fn type_tag() -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    TypeId::of::<(
        cordis_rs::Context,
        LiveLoader,
        LiveEntrySnapshot,
        PreparedModule,
    )>()
    .hash(&mut hasher);
    hasher.finish()
}
pub fn header(factory: Factory) -> Header {
    Header {
        version: 1,
        bytes: std::mem::size_of::<Header>() as u32,
        build: cordis_rs::loader::__CORE_BUILD_ID,
        runtime: cordis_rs::loader::__runtime_identity(),
        types: type_tag(),
        factory: factory as *const () as usize,
    }
}
pub fn prepared<P: Plugin>(prepared: PreparedPlugin<P>) -> Prepared {
    PreparedModule::new(move |loader, location, key, enabled| {
        Box::pin(async move {
            loader
                .insert_at(location, key, prepared, enabled)
                .await
                .map_err(Into::into)
        })
    })
}
pub fn prepare<P: Plugin>(plugin: P, text: &str) -> Result<Prepared, String>
where
    P::Config: serde::de::DeserializeOwned,
{
    let config = serde_json::from_str(text).map_err(|error| error.to_string())?;
    Ok(prepared(
        PreparedPlugin::prepare(plugin, config).map_err(|error| error.to_string())?,
    ))
}
