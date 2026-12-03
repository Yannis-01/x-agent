use super::HttpsModelProtocol;
use model_access_contracts::inference::{CodecHandle, CoreError, ProtocolCodec, ProtocolProfile};
use std::{
    collections::{BTreeMap, btree_map::Entry},
    sync::{Arc, OnceLock, RwLock, Weak},
};

#[derive(Clone)]
pub(crate) enum HttpsCodec {
    Builtin(HttpsModelProtocol),
    Native(Arc<dyn ProtocolCodec>),
}

type CodecMap = RwLock<BTreeMap<String, Arc<HttpsCodec>>>;

/// Resolves the protocol profile used by the HTTPS gateway at route assembly.
#[derive(Clone, Default)]
pub struct HttpsCodecRegistry {
    codecs: Arc<CodecMap>,
}

impl HttpsCodecRegistry {
    /// The two profiles registered by the built-in HTTPS gateway.
    pub fn builtins() -> &'static Self {
        static REGISTRY: OnceLock<HttpsCodecRegistry> = OnceLock::new();
        REGISTRY.get_or_init(|| Self {
            codecs: Arc::new(RwLock::new(
                [
                    HttpsModelProtocol::OpenAiChat,
                    HttpsModelProtocol::OpenAiResponses,
                ]
                .map(|codec| {
                    (
                        codec.profile().to_owned(),
                        Arc::new(HttpsCodec::Builtin(codec)),
                    )
                })
                .into(),
            )),
        })
    }

    pub fn register_codec(
        &self,
        profile: impl Into<String>,
        codec: HttpsModelProtocol,
    ) -> Result<HttpsCodecHandle, HttpsCodecRegistrationError> {
        self.insert(profile.into(), HttpsCodec::Builtin(codec))
    }

    pub fn register_native(
        &self,
        profile: ProtocolProfile,
        codec: Arc<dyn ProtocolCodec>,
    ) -> Result<CodecHandle, CoreError> {
        if &profile != codec.profile() {
            return Err(CoreError::InvalidConfig);
        }
        let handle = self
            .insert(profile.name, HttpsCodec::Native(codec))
            .map_err(|error| match error {
                HttpsCodecRegistrationError::InvalidProfile => CoreError::InvalidConfig,
                HttpsCodecRegistrationError::DuplicateRoute => CoreError::DuplicateRoute,
            })?;
        Ok(CodecHandle::new(move || drop(handle)))
    }

    fn insert(
        &self,
        profile: String,
        codec: HttpsCodec,
    ) -> Result<HttpsCodecHandle, HttpsCodecRegistrationError> {
        if profile.is_empty()
            || profile
                .chars()
                .any(|ch| ch.is_whitespace() || ch.is_control())
        {
            return Err(HttpsCodecRegistrationError::InvalidProfile);
        }
        let mut codecs = self.codecs.write().unwrap_or_else(|err| err.into_inner());
        match codecs.entry(profile.clone()) {
            Entry::Occupied(_) => Err(HttpsCodecRegistrationError::DuplicateRoute),
            Entry::Vacant(entry) => {
                entry.insert(Arc::new(codec));
                Ok(HttpsCodecHandle {
                    codecs: Arc::downgrade(&self.codecs),
                    profile,
                })
            }
        }
    }

    pub fn contains(&self, profile: &str) -> bool {
        self.resolve(profile).is_some()
    }

    pub(crate) fn resolve(&self, profile: &str) -> Option<Arc<HttpsCodec>> {
        self.codecs
            .read()
            .unwrap_or_else(|err| err.into_inner())
            .get(profile)
            .cloned()
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum HttpsCodecRegistrationError {
    #[error("invalid model protocol profile")]
    InvalidProfile,
    #[error("model protocol profile is already registered")]
    DuplicateRoute,
}

/// Removes one registered profile when its owner retires.
pub struct HttpsCodecHandle {
    codecs: Weak<CodecMap>,
    profile: String,
}

impl Drop for HttpsCodecHandle {
    fn drop(&mut self) {
        if let Some(codecs) = self.codecs.upgrade() {
            let retired = codecs
                .write()
                .unwrap_or_else(|err| err.into_inner())
                .remove(&self.profile);
            drop(retired);
        }
    }
}
