use std::{collections::BTreeMap, env, fs, path::PathBuf};

/// 仓库根目录下的生产迁移目录，相对本包目录。
const MIGRATIONS_DIR: &str = "../../../../../migrations";

fn main() {
    // 在编译期读取生产迁移目录，使发布二进制使用固定脚本及 SHA-384 校验和。
    println!("cargo:rerun-if-changed={MIGRATIONS_DIR}");
    let mut migrations = BTreeMap::new();
    for entry in fs::read_dir(MIGRATIONS_DIR).expect("read migrations directory") {
        let path = entry.expect("read migration directory entry").path();
        if !path.is_file() || path.extension().is_none_or(|extension| extension != "sql") {
            continue;
        }
        let file = path
            .file_name()
            .and_then(|file| file.to_str())
            .expect("UTF-8 migration filename");
        let (version, suffix) = file.split_once('_').expect("versioned migration filename");
        let version = version.parse::<i64>().expect("positive migration version");
        assert!(version > 0, "invalid migration version: {file}");
        let direction = if suffix.ends_with(".down.sql") { 1 } else { 0 };
        let description = suffix
            .trim_end_matches(".sql")
            .trim_end_matches(".up")
            .trim_end_matches(".down")
            .replace('_', " ");
        let sql = fs::read(&path).expect("read migration SQL");
        assert!(
            !sql.windows(2).any(|pair| pair == b"\r\n"),
            "migration must use LF line endings: {file}"
        );
        let previous = migrations.insert(
            (version, direction),
            (description, suffix.to_owned(), file.to_owned()),
        );
        assert!(previous.is_none(), "duplicate migration version: {file}");
    }
    let mut source = String::from("const SQL_FILES: &[(i64, &str, &str, &str)] = &[\n");
    for ((version, _), (description, suffix, file)) in migrations {
        // 生成文件只写相对本包目录的路径：`include_str!` 在编译本包时按 `CARGO_MANIFEST_DIR`
        // 解析，与构建脚本运行时所在的工作区无关。多个检出共用同一个 Cargo target 目录时，
        // 缓存的生成文件不会指向另一个已经不存在的检出。
        let path = format!("concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/{MIGRATIONS_DIR}/{file}\")");
        source.push_str(&format!(
            "({version}, {description:?}, {suffix:?}, include_str!({path})),\n"
        ));
    }
    source.push_str("];\n");
    let output = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo build output"));
    fs::write(output.join("migrations.rs"), source).expect("write embedded migrations");
}
