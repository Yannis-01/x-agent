//! 最小 frontmatter 解析器的单元测试。

use crate::{AssetError, parse_frontmatter, read_frontmatter_file};

#[test]
fn parses_name_description_and_body() {
    let raw = "---\nname: safe-edit\ndescription: Edit safely\n---\n# Body\nText\n";
    let frontmatter = parse_frontmatter(raw).unwrap();
    assert_eq!(frontmatter.text("name"), Some("safe-edit"));
    assert_eq!(frontmatter.text("description"), Some("Edit safely"));
    assert!(frontmatter.body.contains("# Body"));
}

#[test]
fn ignores_unknown_fields_and_accepts_crlf() {
    let raw = "---\r\nname: x\r\ndescription: y\r\nunknown: value\r\n---\r\nbody\r\n";
    let frontmatter = parse_frontmatter(raw).unwrap();
    assert_eq!(frontmatter.text("name"), Some("x"));
    assert_eq!(frontmatter.text("description"), Some("y"));
}

#[test]
fn rejects_missing_or_malformed_frontmatter() {
    assert!(matches!(
        parse_frontmatter("# no frontmatter"),
        Err(AssetError::MissingFrontmatter)
    ));
    assert!(matches!(
        parse_frontmatter("---\nname: [\n---\nbody"),
        Err(AssetError::InvalidFrontmatter(_))
    ));
}

#[test]
fn empty_frontmatter_block_is_a_valid_file_without_metadata() {
    let frontmatter = parse_frontmatter("---\n---\n# Just a heading\n\nbody\n").unwrap();
    assert!(frontmatter.values.is_empty());
    assert_eq!(frontmatter.text("name"), None);
    assert!(frontmatter.body.contains("Just a heading"));
}

#[test]
fn scalar_accepts_numbers_and_bools_but_text_does_not() {
    let raw = "---\nversion: 2\nflag: true\nempty: \"\"\nlabel: v3\n---\nbody\n";
    let frontmatter = parse_frontmatter(raw).unwrap();
    // `text` is strict: only non-empty strings.
    assert_eq!(frontmatter.text("version"), None);
    assert_eq!(frontmatter.text("label"), Some("v3"));
    assert_eq!(frontmatter.text("empty"), None);
    // `scalar` is lenient for authors who write bare numbers/bools.
    assert_eq!(frontmatter.scalar("version").as_deref(), Some("2"));
    assert_eq!(frontmatter.scalar("flag").as_deref(), Some("true"));
    assert_eq!(frontmatter.scalar("label").as_deref(), Some("v3"));
    assert_eq!(frontmatter.scalar("empty"), None);
    assert_eq!(frontmatter.scalar("missing"), None);
}

#[test]
fn an_indented_dashes_line_inside_a_block_scalar_is_metadata_not_the_closing_marker() {
    // A YAML block scalar may legitimately contain an indented `---`. Treating
    // that line as the closing marker would cut the frontmatter short and hand
    // the remaining metadata to the model as prompt body.
    let raw = "---\nname: deploy\ndescription: |\n  Run the deploy.\n  ---\n  Then verify.\nversion: 3\n---\nReal body.\n";
    let frontmatter = parse_frontmatter(raw).unwrap();
    assert_eq!(frontmatter.text("name"), Some("deploy"));
    assert_eq!(
        frontmatter.scalar("version").as_deref(),
        Some("3"),
        "metadata after the indented dashes must survive"
    );
    let description = frontmatter.text("description").unwrap();
    assert!(
        description.contains("---"),
        "the block scalar keeps its indented dashes"
    );
    assert!(
        !description.contains("version"),
        "the block scalar must not swallow later fields"
    );
    assert_eq!(
        frontmatter.body, "Real body.\n",
        "nothing from the metadata leaks into the body"
    );
}

#[test]
fn a_closing_marker_with_trailing_whitespace_closes_the_frontmatter() {
    // The opening marker accepts `--- ` (trailing blanks are trimmed), so the
    // closing marker must too. If it did not, a file whose closing line has
    // one trailing space would be rejected as missing frontmatter and the
    // whole asset skipped.
    for closing in ["--- ", "---\t", "--- \t "] {
        let raw = format!("---\nname: deploy\ndescription: Ship\n{closing}\nBody.\n");
        let frontmatter = parse_frontmatter(&raw)
            .unwrap_or_else(|error| panic!("{closing:?} must close the block: {error:?}"));
        assert_eq!(frontmatter.text("name"), Some("deploy"));
        assert_eq!(frontmatter.body, "Body.\n");
    }
}

#[test]
fn an_indented_dashes_line_with_trailing_whitespace_is_not_the_closing_marker() {
    // Leading whitespace is still indentation, so an indented `---` never
    // closes the block, whatever follows it on the line. Each case is checked
    // on where the parser ends the frontmatter: the real closing marker is
    // the unindented `---` two lines later, so the block still has both
    // metadata lines and the body starts at "Body.".
    for indented in [" ---", "\t---", "  --- ", "\t---\t"] {
        let raw = format!("---\nname: x\ndescription: |\n  text\n{indented}\n  more\n---\nBody.\n");
        // The YAML may or may not accept the line; the marker decision is what
        // is under test, so a YAML error is tolerated and only the marker
        // line's effect on the split is asserted.
        let frontmatter = match parse_frontmatter(&raw) {
            Ok(frontmatter) => frontmatter,
            Err(AssetError::InvalidFrontmatter(_)) => {
                // The block was still not closed by the indented line: with the
                // indented line taken for the marker the parse would have failed
                // as MISSING frontmatter's closing marker only if no later
                // `---` existed. Here a later one exists, so a YAML error can
                // only come from the indented line being kept as metadata.
                continue;
            }
            Err(error) => panic!("{indented:?} must not close the block: {error:?}"),
        };
        let description = frontmatter.text("description").unwrap_or_default();
        assert!(
            description.contains("---"),
            "{indented:?} belongs to the metadata, got {description:?}"
        );
        assert_eq!(frontmatter.body, "Body.\n", "{indented:?}");
    }
}

#[test]
fn splitting_returns_the_original_text_and_reassembles_exactly() {
    use crate::{FrontmatterText, split_frontmatter};
    // 拆出的四段按顺序拼回去就是原文件，包括字节序标记和 CRLF 行尾。
    let raw = "\u{feff}---\r\nname: x\r\ntools: [Read]\r\n--- \t\r\nBody.\r\n";
    let text = split_frontmatter(raw).unwrap();
    assert_eq!(
        text,
        FrontmatterText {
            opening: "\u{feff}---\r\n",
            yaml: "name: x\r\ntools: [Read]\r\n",
            closing: "--- \t\r\n",
            body: "Body.\r\n",
        }
    );
    let reassembled = format!("{}{}{}{}", text.opening, text.yaml, text.closing, text.body);
    assert_eq!(reassembled, raw);

    // 结束标记位于文件末尾、后面没有换行符时，正文为空。
    let text = split_frontmatter("---\nname: x\n---").unwrap();
    assert_eq!(text.closing, "---");
    assert_eq!(text.body, "");

    assert!(matches!(
        split_frontmatter("# no frontmatter"),
        Err(AssetError::MissingFrontmatter)
    ));
}

#[test]
fn reading_a_file_stops_at_the_size_limit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big.md");

    // The size check must bound what is actually read, not what `metadata`
    // reported a moment earlier: a file that grows between the check and the
    // read may not be pulled into memory in full.
    let content = "---\nname: big\n---\n".to_string() + &"x".repeat(200_000);
    std::fs::write(&path, &content).unwrap();
    assert!(matches!(
        read_frontmatter_file(&path, 1024),
        Err(AssetError::TooLarge)
    ));

    // Exactly at the limit is accepted, one byte over is not. The padding is
    // derived from the prefix so the arithmetic cannot drift.
    let prefix = "---\nname: a\n---\n";
    let at_limit = format!("{prefix}{}", "y".repeat(1024 - prefix.len()));
    assert_eq!(at_limit.len(), 1024);
    std::fs::write(&path, &at_limit).unwrap();
    assert_eq!(
        read_frontmatter_file(&path, 1024).unwrap().text("name"),
        Some("a")
    );

    let over_limit = format!("{at_limit}y");
    std::fs::write(&path, &over_limit).unwrap();
    assert!(matches!(
        read_frontmatter_file(&path, 1024),
        Err(AssetError::TooLarge)
    ));

    // Only regular files are read. A directory is refused before any read is
    // attempted: on Unix it opens and is then rejected as "not a regular file";
    // on Windows opening it already fails, which surfaces as an I/O error.
    // Either way nothing is read. The same check rejects FIFOs and devices,
    // which on Unix can block or never reach an end when read.
    let directory = read_frontmatter_file(dir.path(), 1024).unwrap_err();
    assert!(
        matches!(directory, AssetError::NotRegularFile | AssetError::Io(_)),
        "a directory must be refused, got {directory:?}"
    );
    assert_eq!(AssetError::NotRegularFile.reason(), "not_regular_file");
    // Missing files are ordinary I/O errors, not panics.
    assert!(matches!(
        read_frontmatter_file(&dir.path().join("missing.md"), 1024),
        Err(AssetError::Io(_))
    ));
}

/// UT for retrying a problematic top-level scalar without changing its value.
#[test]
fn ut_retries_problematic_unquoted_frontmatter_scalars() {
    let parsed =
        crate::parse_frontmatter("---\ndescription: https://example.test/a: b\n---\nbody\n")
            .unwrap();
    assert_eq!(
        parsed.text("description"),
        Some("https://example.test/a: b")
    );
}

/// UT for preserving comments, nested YAML and quoted scalars during retry.
#[test]
fn ut_frontmatter_retry_only_quotes_problematic_top_level_values() {
    let parsed = crate::parse_frontmatter(
        "---\nname: reviewer\ndescription: value: with colon # keep comment\nnested:\n  key: \"value: nested\"\nquoted: \"already: quoted\"\n---\nbody\n",
    )
    .unwrap();
    assert_eq!(parsed.text("description"), Some("value: with colon"));
    assert_eq!(parsed.text("quoted"), Some("already: quoted"));
    let nested = parsed
        .values
        .get("nested")
        .and_then(serde_yaml::Value::as_mapping);
    assert_eq!(
        nested
            .and_then(|mapping| mapping.get(serde_yaml::Value::String("key".to_owned())))
            .and_then(serde_yaml::Value::as_str),
        Some("value: nested")
    );
}
