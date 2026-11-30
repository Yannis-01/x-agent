use quote::{ToTokens, quote};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashSet},
    fs,
    path::{Path, PathBuf},
};
use syn::{ImplItem, Item, TraitItem, Visibility, spanned::Spanned};

fn public(vis: &Visibility) -> bool {
    matches!(vis, Visibility::Public(_))
}
fn walk(path: &Path, files: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(path).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            walk(&path, files);
        } else if path.extension().is_some_and(|value| value == "rs") {
            files.push(path);
        }
    }
}
fn type_name(ty: &syn::Type) -> Option<String> {
    match ty {
        syn::Type::Reference(reference) => type_name(&reference.elem),
        syn::Type::Path(path) => path
            .path
            .segments
            .last()
            .map(|segment| segment.ident.to_string()),
        _ => None,
    }
}
fn record(
    rows: &mut Vec<Value>,
    id: String,
    kind: &str,
    file: &str,
    node: &impl Spanned,
    signature: &impl ToTokens,
) {
    let layer =
        if file.ends_with("/src/sdk/environment.rs") || file.contains("/src/sdk/environment/") {
            "sdk::environment"
        } else if file.ends_with("/src/sdk/validation.rs") {
            "sdk::validation"
        } else if file.ends_with("/src/sdk.rs") || file.contains("/src/sdk/") {
            "sdk"
        } else if file.ends_with("/src/compat/v4.rs") {
            "compat::v4"
        } else if file.contains("/src/compat/") {
            "compat"
        } else if file.ends_with("/src/loader.rs") || file.contains("/src/loader/") {
            "loader"
        } else if file.ends_with("/src/timer.rs") {
            "timer"
        } else {
            "native"
        };
    // Inherent methods retain their type's public path even when implemented
    // by an optional module. The layer still records the feature requirement.
    let id = if layer == "native"
        || (layer == "sdk" && (id.starts_with("Context::") || id.starts_with("PluginRunContext::")))
        || (layer == "timer" && id.starts_with("PluginRunContext::"))
        || (layer == "loader" && (id.starts_with("Context::") || id.starts_with("FiberHandle::")))
    {
        id
    } else {
        format!("{layer}::{id}")
    };
    rows.push(
        json!({"id": id, "layer": layer, "kind": kind, "file": file, "line": node.span().start().line,
        "signature": signature.to_token_stream().to_string(),
        "review_status": "⏳ 待逐项审查", "verification": [],
        "notes": "由 Rust AST 提取；方法存在不证明 TS 行为适配。"}),
    );
}
fn main() {
    let mut args = std::env::args().skip(1);
    let root = args
        .next()
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap());
    let mut paths = Vec::new();
    walk(&root.join("crates/cordis/cordis-rs/src"), &mut paths);
    paths.sort();
    let parsed: Vec<_> = paths
        .into_iter()
        .map(|path| {
            let source = fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
            let hash = format!("{:x}", Sha256::digest(source.as_bytes()));
            let file = syn::parse_file(&source).unwrap();
            (path, file, hash)
        })
        .collect();
    let mut types = HashSet::new();
    for (_, file, _) in &parsed {
        for item in &file.items {
            let name = match item {
                Item::Struct(item) if public(&item.vis) => Some(item.ident.to_string()),
                Item::Enum(item) if public(&item.vis) => Some(item.ident.to_string()),
                Item::Trait(item) if public(&item.vis) => Some(item.ident.to_string()),
                Item::Type(item) if public(&item.vis) => Some(item.ident.to_string()),
                _ => None,
            };
            if let Some(name) = name {
                types.insert(name);
            }
        }
    }
    let mut rows = Vec::new();
    let mut hashes = std::collections::BTreeMap::new();
    for (path, file, hash) in parsed {
        let relative = path
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        hashes.insert(relative.clone(), hash);
        for item in file.items {
            match item {
                Item::Struct(item) if public(&item.vis) => {
                    let name = &item.ident;
                    let generics = &item.generics;
                    let clause = &item.generics.where_clause;
                    let header = quote!(pub struct #name #generics #clause);
                    record(
                        &mut rows,
                        item.ident.to_string(),
                        "struct",
                        &relative,
                        &item.ident,
                        &header,
                    );
                    for (i, field) in item
                        .fields
                        .iter()
                        .enumerate()
                        .filter(|(_, field)| public(&field.vis))
                    {
                        let field_name = field
                            .ident
                            .as_ref()
                            .map(ToString::to_string)
                            .unwrap_or_else(|| i.to_string());
                        record(
                            &mut rows,
                            format!("{}::{field_name}", item.ident),
                            "field",
                            &relative,
                            field,
                            field,
                        );
                    }
                }
                Item::Enum(item) if public(&item.vis) => {
                    let name = &item.ident;
                    let generics = &item.generics;
                    let clause = &item.generics.where_clause;
                    let header = quote!(pub enum #name #generics #clause);
                    record(
                        &mut rows,
                        item.ident.to_string(),
                        "enum",
                        &relative,
                        &item.ident,
                        &header,
                    );
                    for variant in &item.variants {
                        record(
                            &mut rows,
                            format!("{}::{}", item.ident, variant.ident),
                            "variant",
                            &relative,
                            variant,
                            variant,
                        );
                        for field in &variant.fields {
                            if let Some(name) = &field.ident {
                                record(
                                    &mut rows,
                                    format!("{}::{}::{name}", item.ident, variant.ident),
                                    "variant-field",
                                    &relative,
                                    field,
                                    field,
                                );
                            }
                        }
                    }
                }
                Item::Trait(item) if public(&item.vis) => {
                    let name = &item.ident;
                    let generics = &item.generics;
                    let clause = &item.generics.where_clause;
                    let bounds = &item.supertraits;
                    let colon = (!bounds.is_empty()).then_some(quote!(:));
                    let header = quote!(pub trait #name #generics #colon #bounds #clause);
                    record(
                        &mut rows,
                        item.ident.to_string(),
                        "trait",
                        &relative,
                        &item.ident,
                        &header,
                    );
                    for member in item.items {
                        match member {
                            TraitItem::Fn(member) => record(
                                &mut rows,
                                format!("{}::{}", item.ident, member.sig.ident),
                                "trait-fn",
                                &relative,
                                &member.sig,
                                &member.sig,
                            ),
                            TraitItem::Type(member) => record(
                                &mut rows,
                                format!("{}::{}", item.ident, member.ident),
                                "associated-type",
                                &relative,
                                &member,
                                &member,
                            ),
                            TraitItem::Const(member) => record(
                                &mut rows,
                                format!("{}::{}", item.ident, member.ident),
                                "associated-const",
                                &relative,
                                &member,
                                &member,
                            ),
                            _ => (),
                        }
                    }
                }
                Item::Type(item) if public(&item.vis) => record(
                    &mut rows,
                    item.ident.to_string(),
                    "type",
                    &relative,
                    &item,
                    &item,
                ),
                Item::Fn(item) if public(&item.vis) => record(
                    &mut rows,
                    item.sig.ident.to_string(),
                    "fn",
                    &relative,
                    &item.sig,
                    &item.sig,
                ),
                Item::Impl(item) if item.trait_.is_none() => {
                    let Some(name) = type_name(&item.self_ty).filter(|name| types.contains(name))
                    else {
                        continue;
                    };
                    for member in item.items {
                        match member {
                            ImplItem::Fn(member) if public(&member.vis) => record(
                                &mut rows,
                                format!("{name}::{}", member.sig.ident),
                                "method",
                                &relative,
                                &member.sig,
                                &member.sig,
                            ),
                            ImplItem::Const(member) if public(&member.vis) => record(
                                &mut rows,
                                format!("{name}::{}", member.ident),
                                "const",
                                &relative,
                                &member,
                                &member,
                            ),
                            _ => (),
                        }
                    }
                }
                Item::Impl(item)
                    if item.trait_.as_ref().is_some_and(|(path, _)| {
                        path.segments.last().is_some_and(|segment| {
                            segment.ident == "Iterator"
                                || segment.ident == "IntoIterator"
                                || segment.ident == "IntoFuture"
                        })
                    }) =>
                {
                    let Some(name) = type_name(&item.self_ty).filter(|name| types.contains(name))
                    else {
                        continue;
                    };
                    for member in item.items {
                        if let ImplItem::Fn(member) = member {
                            record(
                                &mut rows,
                                format!("{name}::{}", member.sig.ident),
                                "trait-method",
                                &relative,
                                &member.sig,
                                &member.sig,
                            );
                        }
                    }
                }
                _ => (),
            }
        }
    }
    for row in &mut rows {
        let file = row["file"].as_str().unwrap();
        row["source_sha256"] = json!(hashes[file]);
    }
    let ids: BTreeSet<_> = rows.iter().map(|row| row["id"].as_str().unwrap()).collect();
    assert_eq!(ids.len(), rows.len(), "duplicate public API identity");
    let output = args
        .next()
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("tmp/cordis-api-reference/ast.json"));
    let report = json!({"scope": "cordis-rs 公开类型、字段、枚举、trait 及固有方法；不把标准库 trait 派生当成插件能力", "count": rows.len(), "apis": rows});
    fs::create_dir_all(output.parent().expect("inventory output directory")).unwrap();
    fs::write(
        &output,
        serde_json::to_string_pretty(&report).unwrap() + "\n",
    )
    .unwrap();
    println!(
        "Inventoried {} public Rust API records: {}",
        report["count"],
        output.display()
    );
}
