//! Translation coverage: every `t("...")` and `tf("...", ...)` key in the UI
//! and daemon sources must be in every language file with the same `{n}`
//! placeholders, and the files must hold no unused keys.
//!
//! `cargo test -p nyxov-core --test i18n_coverage -- --nocapture`
//! prints the missing keys per language. `NYXOV_I18N_DUMP=1` also writes the
//! sorted key list to `target/i18n-keys.txt`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use nyxov_core::i18n::Language;

fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
    for entry in entries {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rs_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// Adds the string-literal keys of `t("...")` and `tf("...", ...)` calls in
/// `src`. The literal may start on the next line.
fn collect_keys(src: &str, keys: &mut BTreeSet<String>) {
    for call in ["t(", "tf("] {
        for (at, _) in src.match_indices(call) {
            let before = src[..at].chars().next_back();
            if before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
                continue;
            }
            let Some(literal) = src[at + call.len()..].trim_start().strip_prefix('"') else {
                continue;
            };
            let mut key = String::new();
            let mut chars = literal.chars();
            while let Some(c) = chars.next() {
                match c {
                    '"' => break,
                    '\\' => match chars.next() {
                        Some('n') => key.push('\n'),
                        Some('t') => key.push('\t'),
                        // Line continuation: Rust drops the newline and the
                        // leading whitespace of the next line.
                        Some('\r' | '\n') => chars = chars.as_str().trim_start().chars(),
                        Some('u') => {
                            let rest = chars.as_str();
                            let close = rest.find('}').expect("\\u{...} escape");
                            let code = u32::from_str_radix(&rest[1..close], 16).unwrap();
                            key.push(char::from_u32(code).unwrap());
                            chars = rest[close + 1..].chars();
                        }
                        Some(other) => key.push(other),
                        None => break,
                    },
                    _ => key.push(c),
                }
            }
            keys.insert(key);
        }
    }
}

/// The `{n}` placeholders of `text`.
fn placeholders(text: &str) -> BTreeSet<&str> {
    text.split('{')
        .skip(1)
        .filter_map(|part| part.split_once('}'))
        .map(|(inner, _)| inner)
        .filter(|inner| !inner.is_empty() && inner.bytes().all(|b| b.is_ascii_digit()))
        .collect()
}

#[test]
fn translations_cover_sources() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    for dir in ["../nyxov-ui/src", "../nyxov-daemon/src"] {
        rs_files(&root.join(dir), &mut files);
    }
    files.push(root.join("src/files.rs"));
    let mut keys = BTreeSet::new();
    for file in &files {
        collect_keys(&std::fs::read_to_string(file).unwrap(), &mut keys);
    }

    if std::env::var_os("NYXOV_I18N_DUMP").is_some_and(|v| v == "1") {
        let target = std::env::var_os("CARGO_TARGET_DIR")
            .map_or_else(|| root.join("../../target"), PathBuf::from);
        std::fs::create_dir_all(&target).unwrap();
        let dump = target.join("i18n-keys.txt");
        let list: String = keys.iter().map(|k| k.replace('\n', "\\n") + "\n").collect();
        std::fs::write(&dump, list).unwrap();
        println!("wrote {} keys to {}", keys.len(), dump.display());
    }

    let mut problems = Vec::new();
    for key in keys.iter().filter(|k| k.contains("{}")) {
        problems.push(format!("source: {key:?} uses {{}}, use {{0}}"));
    }
    for lang in Language::LANGUAGES
        .into_iter()
        .filter(|&l| l != Language::En)
    {
        let code = lang.code();
        let path = root.join("i18n").join(format!("{code}.toml"));
        let text =
            std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let table: BTreeMap<String, String> =
            toml::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));

        let missing: Vec<&String> = keys.iter().filter(|k| !table.contains_key(*k)).collect();
        if !missing.is_empty() {
            println!("{code}: {} missing", missing.len());
            for key in &missing {
                println!("  {key:?}");
            }
        }
        problems.extend(missing.iter().map(|k| format!("{code}: missing {k:?}")));
        for (key, value) in &table {
            if !keys.contains(key) {
                problems.push(format!("{code}: stale {key:?}"));
            }
            if placeholders(key) != placeholders(value) {
                problems.push(format!("{code}: placeholders differ for {key:?}"));
            }
        }
    }
    assert!(
        problems.is_empty(),
        "{} problems:\n{}",
        problems.len(),
        problems.join("\n")
    );
}
