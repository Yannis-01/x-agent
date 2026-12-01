use cordis_rs::{
    FiberState, InjectSpec, LifecycleError, Plugin, PluginRunContext, PreparationError,
    PreparedPlugin, Runtime, Service, UpdatePreparationError,
};
use std::{convert::Infallible, io, panic::panic_any};
use tokio::runtime::Handle;

struct First;
struct Second;
struct Unnamed;

impl Service for First {
    const NAME: &'static str = "preparation.shared";
}

impl Service for Second {
    const NAME: &'static str = First::NAME;
}

impl Service for Unnamed {
    const NAME: &'static str = "  ";
}

#[derive(Clone, Copy)]
enum Stage {
    Normal,
    EmptyDependency,
    ConflictingDependencies,
    Prepare,
    Inject,
    Apply,
    UpdateControl,
}

struct BadPanicPayload;

impl Drop for BadPanicPayload {
    fn drop(&mut self) {
        panic!("故意让自定义 panic 载荷的析构再次 panic");
    }
}

fn panic_with_bad_payload() -> ! {
    panic_any(BadPanicPayload);
}

struct PreparationFixture {
    panic_in_name: bool,
}

impl Plugin for PreparationFixture {
    type Config = Stage;
    type Input = Stage;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        if self.panic_in_name {
            panic_with_bad_payload();
        }
        "preparation-fixture"
    }

    fn prepare(&self, config: Stage) -> Result<Stage, Infallible> {
        if matches!(config, Stage::Prepare) {
            panic_with_bad_payload();
        }
        Ok(config)
    }

    fn inject(&self, input: &Stage) -> InjectSpec {
        let empty = InjectSpec::none();
        match input {
            Stage::EmptyDependency => empty.require::<Unnamed>(),
            Stage::ConflictingDependencies => empty.require::<First>().optional::<Second>(),
            Stage::Inject => panic_with_bad_payload(),
            _ => empty,
        }
    }

    async fn apply(&self, context: PluginRunContext, input: &Stage) -> Result<(), io::Error> {
        match input {
            Stage::Apply => panic_with_bad_payload(),
            Stage::UpdateControl => {
                context
                    .on_update(|_| async { bad_control() })
                    .map_err(io::Error::other)?;
            }
            _ => {}
        }
        Ok(())
    }
}

fn bad_control() -> Result<(), io::Error> {
    panic_with_bad_payload()
}

fn fixture() -> PreparationFixture {
    PreparationFixture {
        panic_in_name: false,
    }
}

#[tokio::test]
async fn invalid_dependency_declarations_are_rejected_before_admission_or_update() {
    let runtime = Runtime::new(Handle::current());
    for invalid in [Stage::EmptyDependency, Stage::ConflictingDependencies] {
        assert!(PreparedPlugin::prepare(fixture(), invalid).is_err());
    }
    assert!(runtime.snapshot().fibers.is_empty());

    let fiber = runtime
        .context()
        .spawn(PreparedPlugin::prepare(fixture(), Stage::Normal).unwrap())
        .await
        .unwrap();
    let old = fiber.state();
    for invalid in [Stage::EmptyDependency, Stage::ConflictingDependencies] {
        assert!(fiber.prepare_update::<PreparationFixture>(invalid).is_err());
    }
    let unchanged = fiber.settle().await.unwrap();
    assert_eq!(unchanged.config_revision, old.config_revision);
    assert_eq!(unchanged.generation_id, old.generation_id);
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn panicking_payload_destructors_cannot_escape_preparation_boundaries() {
    let runtime = Runtime::new(Handle::current());
    let named = PreparationFixture {
        panic_in_name: true,
    };
    assert!(matches!(
        PreparedPlugin::prepare(named, Stage::Normal),
        Err(PreparationError::Panicked),
    ));
    for panics in [Stage::Prepare, Stage::Inject] {
        assert!(matches!(
            PreparedPlugin::prepare(fixture(), panics),
            Err(PreparationError::Panicked)
        ));
    }
    assert!(runtime.snapshot().fibers.is_empty());

    let fiber = runtime
        .context()
        .spawn(PreparedPlugin::prepare(fixture(), Stage::Normal).unwrap())
        .await
        .unwrap();
    let old = fiber.state();
    for panics in [Stage::Prepare, Stage::Inject] {
        assert!(matches!(
            fiber.prepare_update::<PreparationFixture>(panics),
            Err(UpdatePreparationError::Preparation(
                PreparationError::Panicked
            )),
        ));
    }
    assert_eq!(
        fiber.settle().await.unwrap().generation_id,
        old.generation_id
    );
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn panicking_payload_destructors_preserve_apply_and_update_failure_semantics() {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let failed = context
        .spawn(PreparedPlugin::prepare(fixture(), Stage::Apply).unwrap())
        .await
        .unwrap();
    let state = failed.settle().await.unwrap();
    assert_eq!(state.state, FiberState::Failed);
    assert!(state.failure.is_some());
    failed.dispose().await.unwrap();

    let controlled = context
        .spawn(PreparedPlugin::prepare(fixture(), Stage::UpdateControl).unwrap())
        .await
        .unwrap();
    let old = controlled.state();
    let replacement = controlled
        .prepare_update::<PreparationFixture>(Stage::Normal)
        .unwrap();
    assert!(matches!(
        controlled.update_prepared(replacement).await,
        Err(cordis_rs::UpdateError::NotCommitted(
            LifecycleError::UpdatePanicked
        ))
    ));
    assert_eq!(
        controlled.settle().await.unwrap().generation_id,
        old.generation_id
    );
    controlled.dispose().await.unwrap();
}
