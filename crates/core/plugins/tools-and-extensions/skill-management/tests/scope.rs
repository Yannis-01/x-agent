//! //! 重名由 scope 和 priority 决定，而不是注册顺序。
//!
//! //! 声明 `Project` 的 Provider 胜过声明 `User` 的 Provider；
//! //! 同一 scope 内 `priority()` 高者胜出。正因如此，
//! //! 新来源接入时无需关心自己是在什么时候注册的。

use codeagent_plugin_skill_management::{FileSystemSkillProvider, SkillCatalog};
use skill_command_contracts::SkillCatalogService;
use skill_command_contracts::{
    ExtensionError, ExtensionScope, SkillDefinition, SkillProvider, SkillSummary,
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

/// /// 返回一个固定技能并声明 scope/priority 的 Provider。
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
            enabled: true,
            path: format!("{}:{}", self.scope.as_str(), self.name),
        }])
    }
    fn get(&self, name: &str) -> Result<SkillDefinition, ExtensionError> {
        if name != self.name {
            return Err(ExtensionError::NotFound(name.into()));
        }
        Ok(SkillDefinition {
            summary: self.list()?.remove(0),
            content: self.body.into(),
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
    // // Project 在 user 之后注册——它仍然必须胜出。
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
    // // priority 很高的 User 仍然输给 priority 为 0 的 Project。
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
    // // 低 priority 先注册；后注册的高 priority 胜出。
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

    // // priority 相同：先注册者胜出（稳定、可预测）。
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
    // // 不覆盖 scope()/priority() 的 Provider 仍能正常工作。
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

    // // 直接按 scope 挂载 Provider——不需要 SkillConfig。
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
