use agent_codec_openai_chat::{OpenAiChatCodec, streaming::UsageMode};
use agent_codec_openai_responses::OpenAiResponsesCodec;
use model_access_contracts::inference::Frame;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HttpsModelProtocol {
    OpenAiChat,
    OpenAiResponses,
}

impl HttpsModelProtocol {
    pub fn profile(self) -> &'static str {
        match self {
            Self::OpenAiChat => "openai-chat",
            Self::OpenAiResponses => "openai-responses",
        }
    }

    pub(super) fn endpoint_path(self) -> &'static str {
        match self {
            Self::OpenAiChat => agent_codec_openai_chat::PATH,
            Self::OpenAiResponses => agent_codec_openai_responses::PATH,
        }
    }

    pub(super) fn registered(
        self,
        profile: ProtocolProfile,
        usage_mode: UsageMode,
    ) -> RegisteredCodec {
        RegisteredCodec {
            codec: match self {
                Self::OpenAiChat => Arc::new(OpenAiChatCodec::new(profile, usage_mode)),
                Self::OpenAiResponses => Arc::new(OpenAiResponsesCodec::new(profile)),
            },
            builtin: Some(self),
            has_model_content: match self {
                Self::OpenAiChat => OpenAiChatCodec::has_model_content,
                Self::OpenAiResponses => OpenAiResponsesCodec::has_model_content,
            },
        }
    }
}
use model_access_contracts::inference::{CodecHandle, CoreError, ProtocolCodec, ProtocolProfile};
use std::{
    collections::{BTreeMap, btree_map::Entry},
    sync::{Arc, OnceLock, RwLock, Weak},
};

pub(super) struct RegisteredCodec {
    pub(super) codec: Arc<dyn ProtocolCodec>,
    // The original endpoint and profile markers are part of persisted Turn identities.
    pub(super) builtin: Option<HttpsModelProtocol>,
    pub(super) has_model_content: fn(&Frame) -> bool,
}

type CodecMap = RwLock<BTreeMap<String, Arc<RegisteredCodec>>>;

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
                        Arc::new(codec.registered(
                            ProtocolProfile::named(codec.profile()),
                            UsageMode::GatewayFinal,
                        )),
                    )
                })
                .into(),
            )),
        })
    }

    #[cfg(test)]
    pub(super) fn register_codec(
        &self,
        profile: impl Into<String>,
        codec: HttpsModelProtocol,
    ) -> Result<HttpsCodecHandle, HttpsCodecRegistrationError> {
        let profile = profile.into();
        let codec = codec.registered(
            ProtocolProfile::named(profile.clone()),
            UsageMode::GatewayFinal,
        );
        self.insert(profile, codec)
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
            .insert(
                profile.name,
                RegisteredCodec {
                    codec,
                    builtin: None,
                    has_model_content: |_| true,
                },
            )
            .map_err(|error| match error {
                HttpsCodecRegistrationError::InvalidProfile => CoreError::InvalidConfig,
                HttpsCodecRegistrationError::DuplicateRoute => CoreError::DuplicateRoute,
            })?;
        Ok(CodecHandle::new(move || drop(handle)))
    }

    fn insert(
        &self,
        profile: String,
        codec: RegisteredCodec,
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

    pub(super) fn resolve(&self, profile: &str) -> Option<Arc<RegisteredCodec>> {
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
