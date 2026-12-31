use super::*;

#[test]
fn names_git_checks_are_not_part_paths() {
    for n in [
        ".git",
        ".GIT/config",
        "a/.gitmodules",
        ".gitattributes",
        ".gitignore",
        "x/GITMOD~1",
        "gi7eba~1",
        "GITATT~2",
        "git~1",
        ".git .",
        ".g\u{200c}it",
        "gi7eb~12/a.xml",
        "gi7e~123",
        "g~123456",
        "~1234567",
    ] {
        assert!(!safe_name(n), "{n}");
    }
    for n in [
        "word/document.xml",
        "gif~1.png",
        "git.txt",
        "a/gi.xml",
        "images/logo~2.png",
        "g~12345",
        "ab~12345",
        "gi7e~12x",
    ] {
        assert!(safe_name(n), "{n}");
    }
}

#[test]
fn deep_names_are_not_part_paths() {
    let ok = vec!["a"; limits::MAX_NAME_DEPTH].join("/");
    let deep = vec!["a"; limits::MAX_NAME_DEPTH + 1].join("/");
    assert!(safe_name(&ok));
    assert!(!safe_name(&deep));
    assert!(!safe_name(&"a/".repeat(30_000)));
}
