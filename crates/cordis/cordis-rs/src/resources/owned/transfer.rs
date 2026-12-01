//! Transfer a complete child instance, never individual generation resources.
use super::{MountError, PluginRunContext};
use crate::{
    CleanupFailure, CleanupOwnershipError, DetachedCleanup, FiberHandle, FiberId, GenerationClosed,
    OwnedCleanup, Plugin, PreparedPlugin, effect::RegistrationError, resources::Resources,
    runtime::RuntimeInner,
};
use std::sync::{Arc, Mutex, Weak};

#[derive(Clone)]
pub(crate) struct Owner {
    id: FiberId,
    resources: Weak<Mutex<Resources>>,
    context: crate::Context,
    generation: Weak<crate::effect::Generation>,
    controls: Weak<crate::lifecycle::UpdateControls>,
}
impl Owner {
    pub(crate) fn scope(self) -> Result<PluginRunContext, GenerationClosed> {
        Ok(PluginRunContext {
            id: self.id,
            context: self.context,
            resources: self.resources.upgrade().ok_or(GenerationClosed)?,
            generation: self.generation.upgrade().ok_or(GenerationClosed)?,
            controls: self.controls.upgrade().ok_or(GenerationClosed)?,
        })
    }
}
pub(super) type Link = Arc<Mutex<Option<Owner>>>;
/// Unique right to transfer this child's cleanup responsibility.
/// Dropping this handle leaves responsibility with the current parent.
#[must_use]
pub struct OwnedPlugin {
    child: FiberHandle,
    cleanup: OwnedCleanup,
    link: Link,
}
/// Dropping this detached capsule requests cleanup; await dispose to confirm it.
#[must_use]
pub struct DetachedPlugin {
    child: FiberHandle,
    cleanup: DetachedCleanup,
    link: Link,
}
impl std::fmt::Debug for OwnedPlugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OwnedPlugin")
            .field("fiber", &self.child.id())
            .finish_non_exhaustive()
    }
}
impl std::fmt::Debug for DetachedPlugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DetachedPlugin")
            .field("fiber", &self.child.id())
            .finish_non_exhaustive()
    }
}
#[derive(Debug, thiserror::Error)]
#[error("could not detach plugin: {reason}")]
pub struct DetachPluginError {
    pub reason: CleanupOwnershipError,
    pub plugin: OwnedPlugin,
}
#[derive(Debug, thiserror::Error)]
#[error("could not adopt plugin: {reason}")]
pub struct AdoptPluginError {
    pub reason: CleanupOwnershipError,
    pub plugin: DetachedPlugin,
}

impl OwnedPlugin {
    pub fn child(&self) -> &FiberHandle {
        &self.child
    }
    pub async fn dispose(&self) -> Result<(), CleanupFailure> {
        self.cleanup.dispose().await
    }
    pub fn detach(self) -> Result<DetachedPlugin, DetachPluginError> {
        let Self {
            child,
            cleanup,
            link,
        } = self;
        let runtime = child.context().inner.clone();
        match cleanup.detach_with(|| {
            remove_child(&runtime, &link, child.id());
        }) {
            Ok(cleanup) => Ok(DetachedPlugin {
                child,
                cleanup,
                link,
            }),
            Err(error) => Err(DetachPluginError {
                reason: error.reason,
                plugin: Self {
                    child,
                    cleanup: error.cleanup,
                    link,
                },
            }),
        }
    }
}
impl DetachedPlugin {
    pub fn child(&self) -> &FiberHandle {
        &self.child
    }
    pub async fn dispose(&self) -> Result<(), CleanupFailure> {
        self.cleanup.dispose().await
    }
}

// All relationship changes follow generation gate -> cleanup action -> cleanup
// location -> ownership tree -> child link -> resources. No plugin code runs here.
fn attach_child(
    scope: &PluginRunContext,
    child: &FiberHandle,
    link: &Link,
) -> Result<(), CleanupOwnershipError> {
    let mut tree = scope
        .context
        .inner
        .owned_plugins
        .lock()
        .expect("plugin ownership");
    let mut attachment = link.lock().expect("child owner");
    if attachment.is_some() {
        return Err(CleanupOwnershipError::AlreadyAttached);
    }
    tree.attach(child.id(), scope.id, Arc::downgrade(link))?;
    let previous = scope
        .resources
        .lock()
        .expect("generation resources")
        .children
        .insert(child.id(), child.clone());
    debug_assert!(previous.is_none());
    *attachment = Some(Owner {
        id: scope.id,
        resources: Arc::downgrade(&scope.resources),
        context: scope.context.clone(),
        generation: Arc::downgrade(&scope.generation),
        controls: Arc::downgrade(&scope.controls),
    });
    Ok(())
}
fn remove_child(runtime: &RuntimeInner, link: &Link, child: FiberId) -> Option<FiberId> {
    let mut tree = runtime.owned_plugins.lock().expect("plugin ownership");
    let mut attachment = link.lock().expect("child owner");
    let previous = attachment.take()?;
    tree.detach(child, previous.id);
    let removed = previous.resources.upgrade().and_then(|resources| {
        resources
            .lock()
            .expect("generation resources")
            .children
            .remove(&child)
    });
    drop(attachment);
    drop(tree);
    drop(removed);
    Some(previous.id)
}

impl PluginRunContext {
    pub async fn mount_transferable<P: Plugin>(
        &self,
        prepared: PreparedPlugin<P>,
    ) -> Result<OwnedPlugin, MountError> {
        if self.is_closing() {
            return Err(GenerationClosed.into());
        }
        Ok(self
            .context
            .spawn_child(prepared, |child| self.register_owned_child(child))
            .await?)
    }
    pub fn adopt_plugin(&self, plugin: DetachedPlugin) -> Result<OwnedPlugin, AdoptPluginError> {
        let DetachedPlugin {
            child,
            cleanup,
            link,
        } = plugin;
        match self.adopt_cleanup_with(cleanup, || attach_child(self, &child, &link)) {
            Ok(cleanup) => Ok(OwnedPlugin {
                child,
                cleanup,
                link,
            }),
            Err(error) => Err(AdoptPluginError {
                reason: error.reason,
                plugin: DetachedPlugin {
                    child,
                    cleanup: error.cleanup,
                    link,
                },
            }),
        }
    }
    pub(crate) fn register_owned_child(
        &self,
        child: FiberHandle,
    ) -> Result<OwnedPlugin, GenerationClosed> {
        let link: Link = Arc::new(Mutex::new(None));
        let (held, stop) = (link.clone(), child.clone());
        let runtime = Arc::downgrade(&self.context.inner);
        let registered = self.generation.register_with(
            "child plugin",
            Box::new(move || {
                Box::pin(async move {
                    let owner = runtime
                        .upgrade()
                        .and_then(|runtime| remove_child(&runtime, &held, stop.id()));
                    let result = match owner {
                        Some(owner) => crate::lifecycle::in_fiber(owner, stop.dispose()).await,
                        None => stop.dispose().await,
                    };
                    let report = result.map_err(std::io::Error::other)?;
                    if report.cleanup_failures.is_empty() {
                        Ok(())
                    } else {
                        Err(std::io::Error::other(format!(
                            "child cleanup failed: {} resources",
                            report.cleanup_failures.len()
                        ))
                        .into())
                    }
                })
            }),
            || {
                // This child has a fresh globally unique id and has not run yet.
                attach_child(self, &child, &link)
                    .expect("new child cannot already be owned or form a cycle");
                Ok::<_, std::convert::Infallible>(())
            },
        );
        let effect = match registered {
            Ok(((), effect)) => effect,
            Err(RegistrationError::Closed(error)) => return Err(error),
            Err(RegistrationError::Publish(error)) => match error {},
        };
        let id = child.id();
        let effect = effect.reject_wait(move || crate::lifecycle::invoking_fibers().contains(&id));
        let cleanup = OwnedCleanup::from_handle(self, effect);
        let effect = cleanup.effect_handle();
        let completed = child.clone();
        self.context.inner.executor.spawn(async move {
            if completed
                .wait_disposed()
                .await
                .is_ok_and(|report| report.cleanup_failures.is_empty())
            {
                let _ = effect.dispose().await;
            }
        });
        Ok(OwnedPlugin {
            child,
            cleanup,
            link,
        })
    }
}
