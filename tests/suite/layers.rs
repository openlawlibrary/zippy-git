//! The source files in their layers: calls go one way (CLAUDE.md, section 3).

use std::fs;
use std::path::{Path, PathBuf};

/// Each layer may use the ones after it. The single files in `src/` come last
/// and use no layer.
const LAYERS: [&str; 6] = ["cli", "integration", "document", "storage", "pointer", "compression"];

/// Every .rs file under `folder`.
fn sources(folder: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, found);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            found.push(path);
        }
    }
}

/// The modules named right after `crate::`: one, or those of a list in braces.
fn modules_used(code: &str) -> Vec<&str> {
    let mut used = Vec::new();
    for after in code.split("crate::").skip(1) {
        let Some(list) = after.strip_prefix('{') else {
            used.push(after);
            continue;
        };
        let mut depth = 0;
        let mut start = 0;
        for (at, letter) in list.char_indices() {
            match letter {
                '{' => depth += 1,
                '}' if depth > 0 => depth -= 1,
                ',' | '}' if depth == 0 => {
                    used.push(&list[start..at]);
                    start = at + 1;
                }
                _ => {}
            }
            if letter == '}' && start == at + 1 {
                break;
            }
        }
    }
    let name = |text: &str| text.find(|c: char| !c.is_alphanumeric() && c != '_').unwrap_or(text.len());
    used.into_iter().map(str::trim_start).map(|text| &text[..name(text)]).filter(|name| !name.is_empty()).collect()
}

/// What `file`, a path from `src/`, uses that is above it.
fn wrong_uses(file: &str, code: &str) -> Vec<String> {
    let module = file.split(['/', '.']).next().unwrap();
    let place = |name: &str| LAYERS.iter().position(|layer| *layer == name);
    let own = place(module).unwrap_or(LAYERS.len());
    let code: String =
        code.lines().filter(|line| !line.trim_start().starts_with("//")).flat_map(|line| [line, "\n"]).collect();
    modules_used(&code)
        .into_iter()
        .filter(|used| place(used).is_some_and(|at| at < own))
        .map(|used| format!("src/{file} uses crate::{used}"))
        .collect()
}

#[test]
fn a_lower_layer_does_not_use_a_higher_one() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&src, &mut files);
    for layer in LAYERS {
        assert!(files.contains(&src.join(format!("{layer}.rs"))), "no layer {layer}");
    }
    let mut wrong = Vec::new();
    for path in files {
        let file = path.strip_prefix(&src).unwrap().to_str().unwrap().replace('\\', "/");
        // it brings everything together
        if file != "main.rs" {
            wrong.extend(wrong_uses(&file, &fs::read_to_string(&path).unwrap()));
        }
    }
    assert!(wrong.is_empty(), "calls go one way, {}:\n{}", LAYERS.join(" -> "), wrong.join("\n"));
}

/// The test above sees every way in which the code names a module.
#[test]
fn a_wrong_use_is_found() {
    let wrong = |file, code: &str| wrong_uses(file, code).len();
    assert_eq!(wrong("storage/lfs.rs", "use crate::document::clean;"), 1);
    assert_eq!(
        wrong("storage.rs", "use crate::{\n    cli::{a, b}, git,\n    document, text::{self, one_line},\n};"),
        2
    );
    assert_eq!(wrong("git.rs", "let tree = crate::pointer::tree_of_pointer(data);"), 1);
    assert_eq!(wrong("storage/lfs.rs", "use crate::{pointer, git};\nuse crate::compression::patch;"), 0);
    assert_eq!(wrong("storage/lfs.rs", "// crate::cli reads this"), 0);
}
