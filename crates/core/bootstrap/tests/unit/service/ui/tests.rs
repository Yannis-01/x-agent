//! `/ui` 资源允许列表与 `main.mjs` 静态导入的一致性守卫。

const MAIN_MODULE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../clients/web/main.mjs"
));

/// `main.mjs` 的每个 `./xxx.mjs` 静态导入都必须由 `/ui` 提供，否则页面模块树无法加载。
#[test]
fn every_static_web_module_import_has_a_served_asset() {
    let mut imports = Vec::new();
    for line in MAIN_MODULE.lines() {
        let Some((_, after_from)) = line.split_once("from \"./") else {
            continue;
        };
        let Some((name, _)) = after_from.split_once('"') else {
            continue;
        };
        imports.push(name);
    }
    assert!(
        !imports.is_empty(),
        "main.mjs must import at least one local module"
    );
    for name in imports {
        assert!(
            super::asset(name).is_some(),
            "main.mjs imports {name}, but /ui does not serve it"
        );
    }
}

#[test]
fn prompt_activity_module_is_a_public_asset() {
    assert!(super::is_public_asset("/ui/prompt-activity.mjs"));
    assert!(super::asset("prompt-activity.mjs").is_some());
}
