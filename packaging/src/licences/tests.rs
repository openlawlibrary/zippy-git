use serde_json::json;

use super::{is_copyleft, is_licence_file, linked};

#[test]
fn licence_files_are_known_by_name() {
    for name in ["LICENSE", "LICENSE-MIT", "Licence.txt", "COPYING", "NOTICE", "UNLICENSE", "copyright"] {
        assert!(is_licence_file(name), "{name}");
    }
    assert!(!is_licence_file("README.md") && !is_licence_file("my-license"));
}

#[test]
fn copyleft_only_without_another_choice() {
    assert!(is_copyleft("LGPL-3.0-or-later") && is_copyleft("GPL-2.0"));
    assert!(!is_copyleft("MIT OR LGPL-3.0") && !is_copyleft("MIT"));
}

#[test]
fn only_what_is_compiled_in_counts() {
    let package = |name: &str, kind: &str| {
        json!({ "id": name, "name": name, "version": "1", "license": "MIT", "manifest_path": format!("/{name}/Cargo.toml"),
            "targets": [{ "kind": [kind] }] })
    };
    let needs = |name: &str, kind: Option<&str>| json!({ "pkg": name, "dep_kinds": [{ "kind": kind }] });
    let metadata = json!({
        "packages": [package("zippy", "bin"), package("lib", "lib"), package("deep", "lib"), package("derive", "proc-macro"),
            package("cc", "lib"), package("unrelated", "lib")],
        "resolve": { "root": "zippy", "nodes": [
            { "id": "zippy", "deps": [needs("lib", None), needs("derive", None), needs("cc", Some("build"))] },
            { "id": "lib", "deps": [needs("deep", None), needs("zippy", Some("dev"))] },
            { "id": "deep", "deps": [] },
        ] },
    });
    let (zippy, packages) = linked(&metadata).unwrap();
    assert_eq!(zippy.name, "zippy");
    assert_eq!(packages.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["deep", "lib"]);
}
