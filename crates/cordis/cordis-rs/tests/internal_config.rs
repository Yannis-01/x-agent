use cordis_rs::{InjectSpec, Plugin, PluginRunContext, PreparedPlugin, Runtime, UpdateDecision};
use std::{
    collections::BTreeSet,
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

struct Manager {
    registered: Arc<Mutex<BTreeSet<String>>>,
    checks: Arc<AtomicUsize>,
    inputs: Arc<Mutex<Option<cordis_rs::ConfigRef<Manager>>>>,
}
impl Plugin for Manager {
    type Config = Vec<String>;
    type Input = Vec<String>;
    type PrepareError = std::io::Error;
    type ApplyError = Infallible;
    fn name(&self) -> &str {
        "configuration-fence"
    }
    fn prepare(&self, config: Vec<String>) -> Result<Vec<String>, std::io::Error> {
        if config.iter().any(|name| name.is_empty()) {
            return Err(std::io::Error::other("empty name"));
        }
        Ok(config)
    }
    fn inject(&self, _: &Vec<String>) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, ctx: PluginRunContext, _: &Vec<String>) -> Result<(), Infallible> {
        *self.inputs.lock().unwrap() = Some(ctx.config_ref::<Self>().unwrap());
        let registered = self.registered.clone();
        let checks = self.checks.clone();
        ctx.on_update_decision(move |preview| {
            let next = preview.candidate::<Manager>().unwrap();
            let registered = registered.clone();
            let checks = checks.clone();
            async move {
                checks.fetch_add(1, Ordering::SeqCst);
                if next
                    .iter()
                    .any(|name| registered.lock().unwrap().contains(name))
                {
                    Err(std::io::Error::other(
                        "plugin already registers this server",
                    ))
                } else {
                    Ok(UpdateDecision::Keep)
                }
            }
        })
        .unwrap();
        Ok(())
    }
}
#[tokio::test]
async fn configuration_fence_rechecks_live_registrations_after_prepare_and_veto_preserves_commit() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let registrations = Arc::new(Mutex::new(BTreeSet::new()));
    let checks = Arc::new(AtomicUsize::new(0));
    let saved = Arc::new(Mutex::new(None));
    let owner = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                Manager {
                    registered: registrations.clone(),
                    checks: checks.clone(),
                    inputs: saved.clone(),
                },
                vec!["old".into()],
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let reference = saved.lock().unwrap().clone().unwrap();
    let before = owner.state();
    let candidate = owner.prepare_update::<Manager>(vec!["new".into()]).unwrap();
    registrations.lock().unwrap().insert("new".into()); // Conflict arises after preparation.
    let result = owner.update_prepared(candidate).await.unwrap();
    assert!(result.into_committed().is_err());
    assert_eq!(owner.state().generation_id, before.generation_id);
    assert_eq!(owner.state().config_revision, before.config_revision);
    assert_eq!(
        *reference.snapshot().unwrap().input,
        vec!["old".to_string()]
    );
    assert!(
        owner
            .prepare_update::<Manager>(vec![String::new()])
            .is_err()
    );
    assert_eq!(checks.load(Ordering::SeqCst), 1);
    registrations.lock().unwrap().clear();
    owner
        .update_prepared(owner.prepare_update::<Manager>(vec!["new".into()]).unwrap())
        .await
        .unwrap()
        .into_committed()
        .unwrap();
    assert_eq!(owner.state().generation_id, before.generation_id);
    assert_eq!(
        reference.snapshot().unwrap().revision,
        before.config_revision + 1
    );
    assert_eq!(
        *reference.snapshot().unwrap().input,
        vec!["new".to_string()]
    );
    assert_eq!(checks.load(Ordering::SeqCst), 2);
    owner.restart().await.unwrap();
    assert!(reference.snapshot().is_err());
    owner
        .update_prepared(
            owner
                .prepare_update::<Manager>(vec!["again".into()])
                .unwrap(),
        )
        .await
        .unwrap()
        .into_committed()
        .unwrap();
    assert_eq!(checks.load(Ordering::SeqCst), 3); // Exactly one current-generation guard.
    owner.dispose().await.unwrap();
}
