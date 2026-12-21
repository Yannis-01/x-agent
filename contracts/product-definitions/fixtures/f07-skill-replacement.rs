//! Standalone assembly probe for the preselected skill plugin slot.
//!
//! The slot is the skill plugin's runtime ID, which is the name of the
//! `SkillCatalogService` it publishes. Replacing it replaces the whole plugin:
//! the catalogue, its HTTP routes, its slash commands and the `Skill` and
//! `skill_search` tools it registers.

use std::{
    convert::Infallible,
    future::Future,
    io,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use cordis_rs::{FiberState, Plugin, PluginRunContext};
use core_bootstrap::{AssemblyContext, HostAssembly, HostMount, LocalService, LocalServiceProfile};
use core_contracts::PluginId;

/// The skill plugin's runtime ID: the name of the `SkillCatalogService` it
/// publishes (`skill_command_contracts::SkillCatalogService::NAME`, spelled out
/// because this fixture only depends on `core-bootstrap`, `cordis-rs` and
/// `core-contracts`).
const SLOT: &str = "codeagent.skill.catalog";
const DEFAULT_NAME: &str = SLOT;
const FIXTURE_NAME: &str = "codeagent.f07.fixture.skill-catalog";
const DEADLINE: Duration = Duration::from_secs(120);

struct Replacement(Arc<AtomicUsize>);

impl Plugin for Replacement {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        FIXTURE_NAME
    }
    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        Ok(())
    }

    async fn apply(&self, _: PluginRunContext, _: &()) -> io::Result<()> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

impl HostMount for Replacement {
    fn mount<'a>(
        self: Box<Self>,
        context: &'a mut AssemblyContext<'_>,
    ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + 'a>> {
        Box::pin(async move {
            let handle = context.mount(PluginId::from(SLOT), *self, ()).await?;
            handle.ready().await.map_err(io::Error::other)?;
            Ok(())
        })
    }
}

#[tokio::main]
async fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let replace = match args.as_slice() {
        [] => true,
        [arg] if arg == "--default" => false,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected [--default]",
            ));
        }
    };
    let count = Arc::new(AtomicUsize::new(0));
    let mut plan = HostAssembly::default();
    if replace {
        plan = plan.with_replacement(SLOT, Replacement(Arc::clone(&count)));
    }
    let data_dir = tempfile::tempdir()?;
    let mut service = LocalService::open_with_assembly(
        &data_dir.path().canonicalize()?,
        "127.0.0.1:0".parse().unwrap(),
        "f07-skill-fixture-token",
        &LocalServiceProfile::default(),
        plan,
    )
    .await?;
    let loader = service.native_plugin_loader()?;
    let readiness = service.observe_route_inventory();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let mut serving = tokio::spawn(async move {
        service
            .serve_until(async {
                let _ = stopped.await;
            })
            .await
    });
    let result = async {
        tokio::time::timeout(DEADLINE, readiness).await.map_err(io::Error::other)?
            .map_err(io::Error::other)??;
        let entries = loader.entries();
        let slot: Vec<_> = entries.iter().filter(|entry| entry.key.as_ref() == SLOT).collect();
        let default_entries = entries.iter().filter(|entry| entry.plugin_name.as_ref() == DEFAULT_NAME).count();
        let replacement_entries = entries.iter().filter(|entry| entry.plugin_name.as_ref() == FIXTURE_NAME).count();
        let applies = count.load(Ordering::SeqCst);
        let expected = if replace { FIXTURE_NAME } else { DEFAULT_NAME };
        println!("slot={SLOT} expected={expected} slot_entries={} default_entries={default_entries} replacement_entries={replacement_entries} replacement_applies={applies}", slot.len());
        if slot.len() != 1 || slot[0].plugin_name.as_ref() != expected
            || slot[0].fiber.as_ref().map(|fiber| fiber.state) != Some(FiberState::Active)
            || default_entries != usize::from(!replace)
            || replacement_entries != usize::from(replace)
            || applies != usize::from(replace)
        {
            return Err(io::Error::other("unexpected selected skill implementation"));
        }
        Ok(())
    }.await;
    let _ = stop.send(());
    match tokio::time::timeout(DEADLINE, &mut serving).await {
        Ok(joined) => joined.map_err(io::Error::other)??,
        Err(error) => {
            serving.abort();
            return Err(io::Error::other(error));
        }
    }
    result?;
    println!("shutdown=ok");
    Ok(())
}
