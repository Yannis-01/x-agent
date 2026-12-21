//! 重名由 scope 和 priority 决定，而不是注册顺序。
//!
//! 声明 `Project` 的 Provider 胜过声明 `User` 的 Provider；
//! 同一 scope 内 `priority()` 高者胜出。正因如此，
//! 新来源接入时无需关心自己是在什么时候注册的。

use codeagent_plugin_skill_management::{FileSystemSkillProvider, SkillCatalog};
use skill_command_contracts::SkillCatalogService;
use skill_command_contracts::{
    ExtensionError, ExtensionScope, SkillDefinition, SkillFields, SkillProvider, SkillState,
    SkillSummary,
};
use std::{fs, path::Path, sync::Arc};
use tempfile::TempDir;

fn write(root: &Path, name: &str, body: &str) {
    let dir = root.join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {name}\n---\n{body}\n"),
    )
    .unwrap();
}

/// 返回一个固定技能并声明 scope/priority 的 Provider。
struct Fixed {
    name: &'static str,
    body: &'static str,
    scope: ExtensionScope,
    priority: u32,
}

impl SkillProvider for Fixed {
    fn list(&self) -> Result<Vec<SkillSummary>, ExtensionError> {
        Ok(vec![SkillSummary {
            name: self.name.into(),
            description: self.name.into(),
            when_to_use: None,
            version: None,
            scope: self.scope,
            state: SkillState::On,
            path: format!("{}:{}", self.scope.as_str(), self.name),
            is_bundle: false,
            fields: SkillFields::default(),
        }])
    }
    fn get(&self, name: &str) -> Result<SkillDefinition, ExtensionError> {
        if name != self.name {
            return Err(ExtensionError::NotFound(name.into()));
        }
        Ok(SkillDefinition {
            summary: self.list()?.remove(0),
            content: self.body.into(),
            directory: Default::default(),
        })
    }
    fn scope(&self) -> ExtensionScope {
        self.scope
    }
    fn priority(&self) -> u32 {
        self.priority
    }
}

#[test]
fn project_scope_beats_user_scope_regardless_of_registration_order() {
    let catalog = SkillCatalogService::new(SkillCatalog::new(None));
    // Project 在 user 之后注册——它仍然必须胜出。
    let _u = catalog.register_provider(Arc::new(Fixed {
        name: "x",
        body: "from user",
        scope: ExtensionScope::User,
        priority: 0,
    }));
    let _p = catalog.register_provider(Arc::new(Fixed {
        name: "x",
        body: "from project",
        scope: ExtensionScope::Project,
        priority: 0,
    }));
    assert_eq!(catalog.load("x").unwrap(), "from project");
    assert_eq!(catalog.list().unwrap()[0].scope, ExtensionScope::Project);
}

#[test]
fn scope_beats_priority() {
    let catalog = SkillCatalogService::new(SkillCatalog::new(None));
    // priority 很高的 User 仍然输给 priority 为 0 的 Project。
    let _u = catalog.register_provider(Arc::new(Fixed {
        name: "x",
        body: "user hi",
        scope: ExtensionScope::User,
        priority: 100,
    }));
    let _p = catalog.register_provider(Arc::new(Fixed {
        name: "x",
        body: "project lo",
        scope: ExtensionScope::Project,
        priority: 0,
    }));
    assert_eq!(catalog.load("x").unwrap(), "project lo");
}

#[test]
fn priority_breaks_ties_inside_the_same_scope_before_registration_order() {
    let catalog = SkillCatalogService::new(SkillCatalog::new(None));
    // 低 priority 先注册；后注册的高 priority 胜出。
    let _lo = catalog.register_provider(Arc::new(Fixed {
        name: "x",
        body: "lo",
        scope: ExtensionScope::User,
        priority: 1,
    }));
    let _hi = catalog.register_provider(Arc::new(Fixed {
        name: "x",
        body: "hi",
        scope: ExtensionScope::User,
        priority: 5,
    }));
    assert_eq!(catalog.load("x").unwrap(), "hi");

    // priority 相同：先注册者胜出（稳定、可预测）。
    let catalog = SkillCatalogService::new(SkillCatalog::new(None));
    let _first = catalog.register_provider(Arc::new(Fixed {
        name: "y",
        body: "first",
        scope: ExtensionScope::User,
        priority: 3,
    }));
    let _second = catalog.register_provider(Arc::new(Fixed {
        name: "y",
        body: "second",
        scope: ExtensionScope::User,
        priority: 3,
    }));
    assert_eq!(catalog.load("y").unwrap(), "first");
}

#[test]
fn unregistering_the_winner_falls_back_to_the_next_scope() {
    let catalog = SkillCatalogService::new(SkillCatalog::new(None));
    let _u = catalog.register_provider(Arc::new(Fixed {
        name: "x",
        body: "user",
        scope: ExtensionScope::User,
        priority: 0,
    }));
    let p = catalog.register_provider(Arc::new(Fixed {
        name: "x",
        body: "project",
        scope: ExtensionScope::Project,
        priority: 0,
    }));
    assert_eq!(catalog.load("x").unwrap(), "project");
    drop(p);
    assert_eq!(catalog.load("x").unwrap(), "user");
    assert_eq!(catalog.list().unwrap()[0].scope, ExtensionScope::User);
}

#[test]
fn a_default_provider_is_user_scope_with_zero_priority() {
    struct Plain;
    impl SkillProvider for Plain {
        fn list(&self) -> Result<Vec<SkillSummary>, ExtensionError> {
            Ok(vec![])
        }
        fn get(&self, _: &str) -> Result<SkillDefinition, ExtensionError> {
            Err(ExtensionError::NotFound(String::new()))
        }
    }
    // 不覆盖 scope()/priority() 的 Provider 仍能正常工作。
    let catalog = SkillCatalogService::new(SkillCatalog::new(None));
    let _r = catalog.register_provider(Arc::new(Plain));
    assert!(catalog.list().unwrap().is_empty());
}

#[test]
fn filesystem_providers_are_per_scope_and_project_overrides_user() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    write(user.path(), "only-user", "u");
    write(project.path(), "only-project", "p");
    write(user.path(), "both", "user body");
    write(project.path(), "both", "project body");

    // 直接按 scope 挂载 Provider——不需要 SkillConfig。
    let catalog = SkillCatalogService::new(SkillCatalog::new(None));
    let _u = catalog.register_provider(Arc::new(FileSystemSkillProvider::user(user.path())));
    let _p = catalog.register_provider(Arc::new(FileSystemSkillProvider::project(project.path())));

    let all = catalog.list().unwrap();
    let names: Vec<_> = all.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["both", "only-project", "only-user"]);
    let by = |n: &str| all.iter().find(|s| s.name == n).unwrap();
    assert_eq!(by("only-user").scope, ExtensionScope::User);
    assert_eq!(by("only-project").scope, ExtensionScope::Project);
    assert_eq!(by("both").scope, ExtensionScope::Project);
    assert_eq!(catalog.load("both").unwrap(), "project body");
}

/// 在回调里回读同一个目录的 Provider：先查一条基础技能，再返回自己的结果。
struct ReadsBack {
    inner: Fixed,
    /// 指向所属目录的弱引用：Provider 与目录互相引用，用 `Weak` 避免引用环。
    catalog: std::sync::Weak<SkillCatalogService>,
    /// 防止回读再次触发自身：只在最外层回调里回读一次。
    reading: std::sync::atomic::AtomicBool,
}

impl ReadsBack {
    /// 回读一次目录。已经在回读中时直接返回，避免无限递归。
    fn read_back(&self, action: impl FnOnce(&SkillCatalogService)) {
        if self.reading.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        if let Some(catalog) = self.catalog.upgrade() {
            action(&catalog);
        }
        self.reading
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

impl SkillProvider for ReadsBack {
    fn list(&self) -> Result<Vec<SkillSummary>, ExtensionError> {
        // Re-enter the same catalogue while our own `list` is in progress.
        // If the catalogue held its providers lock across this callback, the
        // read-back below would wait on that lock forever.
        self.read_back(|catalog| {
            let _ = catalog.list();
        });
        self.inner.list()
    }
    fn get(&self, name: &str) -> Result<SkillDefinition, ExtensionError> {
        self.read_back(|catalog| {
            let _ = catalog.get("base");
        });
        self.inner.get(name)
    }
    fn scope(&self) -> ExtensionScope {
        self.inner.scope()
    }
    fn priority(&self) -> u32 {
        self.inner.priority()
    }
}

#[test]
fn a_provider_that_reads_back_into_the_same_catalogue_does_not_deadlock() {
    // `list()` and `get()` run external code. The catalogue must not hold its
    // providers lock while calling them, or a provider that consults the same
    // catalogue waits forever on the lock the caller already holds.
    let catalog = Arc::new(SkillCatalogService::new(SkillCatalog::new(None)));
    let _base = catalog.register_provider(Arc::new(Fixed {
        name: "base",
        body: "Base.",
        scope: ExtensionScope::User,
        priority: 0,
    }));
    // The provider is bound to the catalogue through a Weak reference, so the
    // re-entrant read really happens (and the Arc cycle is avoided).
    let reads_back = ReadsBack {
        inner: Fixed {
            name: "wrapped",
            body: "Wrapped.",
            scope: ExtensionScope::User,
            priority: 1,
        },
        catalog: Arc::downgrade(&catalog),
        reading: std::sync::atomic::AtomicBool::new(false),
    };
    let _wrapped = catalog.register_provider(Arc::new(reads_back));

    // Both calls re-enter the catalogue from inside a provider callback.
    let names: Vec<String> = catalog
        .list()
        .unwrap()
        .into_iter()
        .map(|s| s.name)
        .collect();
    assert_eq!(names, ["base", "wrapped"]);
    assert_eq!(catalog.get("wrapped").unwrap().content, "Wrapped.");
    assert_eq!(catalog.load("base").unwrap(), "Base.");
}

/// 持有同一目录中另一条注册句柄的 Provider。句柄是 RAII 的：Provider 被
/// 销毁时句柄随之销毁，而这会再次进入目录去注销。
struct OwnsAnotherRegistration {
    inner: Fixed,
    _other: skill_command_contracts::SkillProviderRegistration,
}

impl SkillProvider for OwnsAnotherRegistration {
    fn list(&self) -> Result<Vec<SkillSummary>, ExtensionError> {
        self.inner.list()
    }
    fn get(&self, name: &str) -> Result<SkillDefinition, ExtensionError> {
        self.inner.get(name)
    }
    fn scope(&self) -> ExtensionScope {
        self.inner.scope()
    }
    fn priority(&self) -> u32 {
        self.inner.priority()
    }
}

#[test]
fn unregistering_a_provider_that_owns_another_registration_does_not_deadlock() {
    // A plugin may keep several registrations together in one provider. If the
    // catalogue holds the provider's last Arc, removing it destroys the
    // provider, whose drop releases the other registration, which re-enters
    // the catalogue. That re-entry must happen after the providers lock is
    // released, or the unregister waits forever on the lock it holds.
    let catalog = SkillCatalogService::new(SkillCatalog::new(None));
    let other = catalog.register_provider(Arc::new(Fixed {
        name: "other",
        body: "Other.",
        scope: ExtensionScope::User,
        priority: 0,
    }));
    // The catalogue must end up as the ONLY owner of the owning provider, so
    // that unregistering it really destroys it.
    let owner_id = catalog
        .register_provider(Arc::new(OwnsAnotherRegistration {
            inner: Fixed {
                name: "owner",
                body: "Owner.",
                scope: ExtensionScope::User,
                priority: 1,
            },
            _other: other,
        }))
        .id();

    // Before the fix this line deadlocked; the test has no timeout, so a
    // regression hangs visibly instead of failing softly.
    catalog.unregister_provider(owner_id);

    let names: Vec<String> = catalog
        .list()
        .unwrap()
        .into_iter()
        .map(|s| s.name)
        .collect();
    assert!(
        names.is_empty(),
        "the owner and the registration it held are both gone, found {names:?}"
    );
    // The lock is usable again.
    let _again = catalog.register_provider(Arc::new(Fixed {
        name: "owner",
        body: "Owner again.",
        scope: ExtensionScope::User,
        priority: 1,
    }));
    assert_eq!(catalog.load("owner").unwrap(), "Owner again.");
}

#[test]
fn a_retired_catalogue_cannot_overwrite_the_state_a_newer_one_wrote() {
    // A catalogue that has been retired may still be referenced through a
    // handle a caller holds. Its memory holds an older copy of the disabled
    // set; if it could still write, it would replace the whole state file and
    // undo what the newer catalogue has already persisted.
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    let state = user.path().join("skills.json");
    write(user.path(), "first", "First.");
    write(user.path(), "second", "Second.");
    let config = || codeagent_plugin_skill_management::SkillConfig {
        user_root: user.path().to_owned(),
        project_root: project.path().to_owned(),
        additional_root: None,
        state_path: Some(state.clone()),
        max_file_bytes: 64 * 1024,
        tool: None,
        commands: None,
    };
    let old = SkillCatalogService::new(SkillCatalog::load(&config()).unwrap());
    let new = SkillCatalogService::new(SkillCatalog::load(&config()).unwrap());

    // The newer catalogue disables a skill; that reaches the state file.
    new.set_enabled("first", false).unwrap();
    assert!(fs::read_to_string(&state).unwrap().contains("first"));

    // The old catalogue is retired. Writing through it is now refused, so the
    // newer catalogue's state survives.
    old.retire();
    let refused = old.set_enabled("second", false);
    assert!(
        matches!(refused, Err(ExtensionError::Unavailable(ref reason)) if reason.contains("retired")),
        "{refused:?}"
    );
    let persisted = fs::read_to_string(&state).unwrap();
    assert!(persisted.contains("first"), "{persisted}");
    assert!(
        !persisted.contains("second"),
        "the refused write must not land: {persisted}"
    );

    // Reading through the retired catalogue still works, and the newer
    // catalogue can keep writing.
    assert!(old.list().is_ok());
    new.set_enabled("first", true).unwrap();
    assert!(!fs::read_to_string(&state).unwrap().contains("first"));
}
