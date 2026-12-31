//! `git zippy install` and the repository it is run in. It configures the
//! filter for the user, and sets up the current repository (hooks, the
//! container's fetch refspec) only when that one uses zippy. Any other
//! repository stays exactly as it was.

use crate::framework::*;

/// A repository without zippy whose origin has one commit.
fn plain_clone() -> (Scenario, Client) {
    let scenario = Scenario::new();
    let repo = scenario.clone("plain");
    repo.write("README", "no documents here\n");
    repo.run(&["add", "README"]);
    repo.commit("plain");
    repo.run(&["push", "-q", "origin", "HEAD:main"]);
    (scenario, repo)
}

fn hooks(repo: &Repo) -> Vec<String> {
    let dir = repo.path.join(repo.git(&["rev-parse", "--git-path", "hooks"]));
    let all = std::fs::read_dir(dir).into_iter().flatten().flatten();
    let mut names: Vec<String> = all.map(|e| e.file_name().into_string().unwrap()).collect();
    names.retain(|n| !n.ends_with(".sample"));
    names.sort();
    names
}

#[test]
fn unrelated_repository_is_left_alone() {
    let (_scenario, plain) = plain_clone();
    let state = || (hooks(&plain), plain.git(&["config", "--local", "--list"]), plain.git(&["for-each-ref"]));
    let before = state();
    plain.run(&["zippy", "install"]);
    assert_eq!(state(), before);
    plain.run(&["fetch", "origin"]);
}

#[test]
fn repository_with_documents_is_set_up() {
    let (_scenario, repo) = plain_clone();
    repo.track_as(&["*.docx"], Lfs::Images);
    repo.commit("track documents");
    assert!(!hooks(&repo).contains(&"pre-push".to_string()));
    repo.run(&["zippy", "install"]);
    checks::hooks_installed(&repo);
    assert!(repo.git(&["config", "--get-all", "remote.origin.fetch"]).contains("refs/zippy/"));
}

/// Usage, exit 2, and the global configuration is not touched.
#[test]
fn unknown_option() {
    let (_scenario, repo) = plain_clone();
    let before = repo.git(&["config", "--global", "--list"]);
    let out = repo.try_run(&["zippy", "install", "--python", "no-such-python"]);
    assert_eq!(out.code, 2, "{out}");
    assert!(
        out.stderr().contains("unexpected argument '--python'") && out.stderr().contains("Usage: git zippy install"),
        "{out}"
    );
    assert_eq!(repo.git(&["config", "--global", "--list"]), before);
}

/// A clone made before zippy was installed holds pointer text. install lists
/// ten of the files and counts the others; `git zippy checkout` restores all.
#[test]
fn install_lists_files_that_hold_pointer_text() {
    let paths: Vec<String> = (0..12).map(|i| format!("d{i:02}.docx")).collect();
    let documents: Vec<(&str, &'static str)> = paths.iter().map(|p| (p.as_str(), "small")).collect();
    let (scenario, p) = pushed(Pushed::docs(&documents));
    let clone = scenario.clone_with("early", &[], &[("GIT_CONFIG_GLOBAL", &scenario.config_without_zippy())]);
    let said = clone.run(&["zippy", "install"]).stdout();
    assert!(said.contains("12 file(s) here still hold pointer text") && said.contains("... and 2 more"), "{said}");
    assert!(said.contains("d09.docx") && !said.contains("d10.docx"), "{said}");
    clone.run(&["zippy", "checkout"]);
    assert!(paths.iter().all(|path| clone.read(path) == p.read(path)));
}

/// What `git zippy track` writes for its options: one line per pattern, with
/// the attributes that are not zippy's kept.
fn track_line(before: &str, args: &[&str], after: &str) {
    let scenario = Scenario::new();
    let p = scenario.clone("client");
    p.write(".gitattributes", before);
    p.run(&[&["zippy", "track", "*.docx"], args].concat());
    let base = "*.docx filter=zippy merge=binary -text";
    assert_eq!(p.read_text(".gitattributes"), after.replace("BASE", base) + "\n");
}

cases! { track_line:
    usual_images => ("", &["--lfs"], "BASE zippy-lfs=jpg,jpeg,png"),
    some_extensions => ("", &["--lfs=.PNG, gif,"], "BASE zippy-lfs=png,gif"),
    no_extension => ("", &["--lfs="], "BASE"),
    the_last_option_counts => ("", &["--lfs", "--no-lfs"], "BASE"),
    the_last_option_counts_again => ("", &["--no-lfs", "--lfs=gif", "--lfs"], "BASE zippy-lfs=jpg,jpeg,png"),
    two_lines_become_one => ("*.docx diff=word eol=lf\n*.txt text\n*.docx diff=other text\n", &[], "BASE eol=lf diff=other\n*.txt text"),
}

#[test]
fn nothing_is_tracked() {
    let scenario = Scenario::new();
    let p = scenario.clone("client");
    assert!(p.git(&["zippy", "track"]).contains("Nothing is tracked"));
    assert!(p.git(&["zippy", "env"]).contains("no filter=zippy pattern in .gitattributes"));
    // the hooks it finds are told apart
    p.git(&["lfs", "install", "--local", "--force"]);
    assert!(p.git(&["zippy", "env"]).contains("hook pre-push     lfs\n"));
    // the filter by hand: what is no pointer stays as it is
    let out = p.zippy(&["smudge", "a.docx"]).input("no pointer").run().check();
    assert_eq!(out.stdout(), "no pointer");
}

/// Hooks of another tool are in place: every document that is added comes with
/// a warning, and the lines to add. Outside a repository uninstall removes the
/// filter alone.
#[test]
fn hooks_of_another_tool() {
    let scenario = Scenario::new();
    let p = scenario.clone("client");
    p.install_hook("pre-push", "exit 0\n");
    p.track();
    p.write("a.docx", document("docx").text(3, 1).bytes());
    let said = p.run(&["add", "a.docx"]).stderr();
    assert!(said.contains("another tool's hooks are in place") && said.contains("hook pre-push"), "{said}");
    let outside = scenario.dir.join("outside");
    std::fs::create_dir(&outside).unwrap();
    let said = p.run(&["-C", outside.to_str().unwrap(), "zippy", "uninstall"]).stdout();
    assert!(said.contains("filter configuration removed") && !said.contains("  pre-push:"), "{said}");
}

/// checkout of a path that holds its document already.
#[test]
fn checkout_with_nothing_to_restore() {
    let (_scenario, p) = pushed(Pushed::docs(&[("a.docx", "small")]));
    assert!(p.git(&["zippy", "checkout", "a.docx"]).contains("no pointer files to restore"));
}
