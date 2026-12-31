use super::*;

/// The path of this program goes into the hooks, which sh runs.
#[test]
fn a_path_is_one_word_for_sh() {
    for (path, word) in [
        ("/usr/bin/git-zippy", "/usr/bin/git-zippy"),
        ("C:/Program Files/git-zippy.exe", "'C:/Program Files/git-zippy.exe'"),
        ("/home/o'neil/git-zippy", "'/home/o'\"'\"'neil/git-zippy'"),
        ("", "''"),
    ] {
        assert_eq!(script_word(path), word);
    }
}
