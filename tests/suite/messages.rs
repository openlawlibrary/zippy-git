//! What zippy prints and writes to its log. File names and texts from the
//! repository are shown on one line with control characters visible, suggested
//! commands can be pasted, and files the repository tracks are not written to.

use crate::framework::documents::base_and;
use crate::framework::tasks::rewrite_pointer;
use crate::framework::zip::{Entry, raw_zip};
#[cfg(unix)]
use crate::framework::*;
use crate::remotes::one;

const ESC: &str = "\x1b";

/// An origin whose main has a pointer that cannot be rebuilt.
#[cfg(unix)]
fn broken_pointer(name: &str, link: Option<(&str, &str)>) -> Scenario {
    let scenario = Scenario::new();
    let p = scenario.clone("author");
    p.track_as(&["*.docx"], Lfs::No);
    p.commit("track documents");
    if let Some((path, target)) = link {
        std::os::unix::fs::symlink(target, p.path.join(path)).unwrap();
        p.run(&["add", path]);
    }
    let text = format!(
        "ZIPPY-POINTER x\nVERSION 1.0\nTREE {}\nHASH {}\nPROFILE zlib-6-8-15-0\nDEFAULTS ver=20 flags=0 method=8 \
         time=0 date=33 made=45 cdver=20 cdtime=0 cddate=33 iattr=0 eattr=0 dd=0 lextra= cextra= comment=\n\
         ENTRY a.xml\n",
        "1".repeat(40),
        "0".repeat(64)
    );
    p.stage_blob(name, text);
    p.run(&["commit", "-q", "--no-verify", "-m", "broken"]);
    p.run(&["push", "-q", "--no-verify", "origin", "HEAD:main"]);
    scenario
}

/// What the clone prints.
#[cfg(unix)]
fn clone_reader(scenario: &Scenario) -> String {
    scenario.at(scenario.client_dir()).run(&["clone", &scenario.url, "reader"]).stderr()
}

/// The repository holds `zippy_smudge.log` as a link to a file outside the
/// clone: nothing outside changes, and the failure is reported on the terminal.
#[cfg(unix)]
#[test]
fn log_is_not_written_through_a_link() {
    let scenario = broken_pointer("zz.docx", Some(("zippy_smudge.log", "../../outside.txt")));
    let outside = scenario.dir.join("outside.txt");
    std::fs::write(&outside, "mine\n").unwrap();
    let said = clone_reader(&scenario);
    assert_eq!(std::fs::read_to_string(outside).unwrap(), "mine\n");
    assert!(scenario.client_dir().join("reader/zippy_smudge.log").is_symlink());
    assert!(said.contains("not writing zippy_smudge.log") && said.contains("zz.docx"), "{said}");
}

/// The repository tracks a file of that name: no line is added to it.
#[test]
fn log_is_not_written_into_a_tracked_file() {
    let (_scenario, p) = one();
    p.write("zippy_smudge.log", "committed by someone\n");
    p.run(&["add", "-f", "zippy_smudge.log"]);
    let text = rewrite_pointer(&p.pointer_text("HEAD", "a.docx"), &[("TREE", Some(&"1".repeat(40)))]);
    p.commit_pointer("c.docx", &text);
    let said = p.run(&["checkout", "--", "c.docx"]).stderr();
    assert!(p.read("c.docx") == text);
    assert_eq!(p.read_text("zippy_smudge.log"), "committed by someone\n");
    assert!(said.contains("tracks a file of that name"), "{said}");
}

/// `git status` does not list the log and `git add -A` does not stage it, by a
/// line in this clone's own exclude file.
#[test]
fn log_is_not_offered_to_git_add() {
    let (_scenario, p) = one();
    p.write("broken.docx", "PK this is not a zip");
    p.run(&["add", "broken.docx"]);
    assert!(p.exists("zippy_clean.log"));
    assert!(!p.status().contains("zippy_clean.log"));
    p.run(&["add", "-A"]);
    assert!(!p.git(&["ls-files"]).contains("zippy_clean.log"));
    assert!(!p.read_text(".gitignore").contains("zippy_"));
}

#[cfg(unix)]
#[test]
fn file_name_stays_on_one_line() {
    let scenario = broken_pointer(&format!("x\nSECOND LINE {ESC}[2J.docx"), None);
    let said = clone_reader(&scenario);
    assert!(!said.contains(ESC) && said.contains("\\x1b[2J") && said.contains("x\\nSECOND LINE"), "{said}");
    let log = std::fs::read_to_string(scenario.client_dir().join("reader/zippy_smudge.log")).unwrap();
    assert!(!log.is_empty() && !log.contains(ESC));
    assert!(log.lines().all(|l| l.as_bytes()[..4].iter().all(u8::is_ascii_digit)), "{log}");
    assert!(!said.lines().any(|l| l.starts_with("SECOND")), "{said}");
}

#[cfg(unix)]
#[test]
fn verify_shows_control_characters() {
    let (_scenario, p) = one();
    p.stage_blob(&format!("plain{ESC}[31m\nred.docx"), document("docx").text(2, 9).bytes());
    p.commit("plain");
    let said = p.run(&["zippy", "verify"]).stdout();
    assert!(!said.contains(ESC) && said.contains("plain\\x1b[31m\\nred.docx"), "{said}");
    assert_eq!(said.lines().filter(|l| l.starts_with("PLAIN DOCUMENT ")).count(), 1);
}

/// A character that reorders the text after it is shown too.
#[cfg(unix)]
#[test]
fn names_that_reorder_text_are_shown() {
    let (_scenario, p) = one();
    let text = p.pointer_text("HEAD", "a.docx");
    let name = "x\nSECOND \u{202e}gnp.docx";
    p.commit_pointer(name, &text);
    p.write(name, &text);
    let said = p.try_run(&["zippy", "verify"]).stdout();
    assert!(said.contains("POINTER TEXT  x\\nSECOND \\u{202e}gnp.docx"), "{said}");
    let said = p.cmd(&["zippy", "clean", name]).input("PK\x03\x04 not a zip").run().stderr();
    assert!(said.contains("stored whole") && !said.contains('\u{202e}'), "{said}");
    assert!(!said.lines().any(|l| l.starts_with("SECOND")), "{said}");
}

/// The reason why a pointer is refused quotes the pointer's own text.
#[test]
fn quoted_pointer_text_shows_control_characters() {
    let (_scenario, p) = one();
    let text = String::from_utf8(p.pointer_text("HEAD", "a.docx")).unwrap();
    let text = text.replacen("DEFAULTS ", &format!("NEW{ESC}[2Jkey\nDEFAULTS "), 1);
    let out = crate::robustness::smudge_refuses(&p, text.as_bytes(), "\\x1b[2J");
    assert!(!out.stderr().contains(ESC), "{out}");
}

/// An entry that cannot be unpacked is named in the log.
#[test]
fn entry_names_are_shown_in_the_log() {
    let (_scenario, p) = one();
    let name = format!("word/x\nSECOND {ESC}[2J.xml");
    p.write("enc.docx", raw_zip(&base_and(vec![Entry::new(name, 1, 8, vec![1, 2, 3], b"secret")])));
    p.run(&["add", "enc.docx"]);
    let log = p.read_text("zippy_clean.log");
    assert!(log.contains("SECOND") && !log.contains(ESC), "{log}");
    assert!(!log.lines().any(|l| l.starts_with("SECOND")), "{log}");
}

/// A name goes into a suggested command as one quoted word. cmd.exe and
/// PowerShell do not read that quoting: there the name stays out of it.
#[test]
fn suggested_commands_quote_names() {
    let (_scenario, p) = one();
    let name = "My $(touch x) Report.docx";
    p.write(name, [&p.pointer_text("HEAD", "a.docx")[..], b"# edited\n"].concat());
    let said = p.try_run(&["add", name]).stderr();
    p.write(".gitattributes", p.read_text(".gitattributes") + "$(touch${IFS}x)*.docx filter=zippy\n");
    let env = p.try_run(&["zippy", "env"]).stdout();
    if cfg!(windows) {
        assert!(said.contains("-- <path>") && !said.contains("$(touch x) Report.docx'"), "{said}");
        assert!(env.contains("git zippy track <path>") && !env.contains("git zippy track '$("), "{env}");
    } else {
        assert!(said.contains(&format!("rm -f -- '{name}' && git checkout -- '{name}'")), "{said}");
        assert!(env.contains("git zippy track '$(touch${IFS}x)*.docx'"), "{env}");
    }
}

/// .gitattributes is a link to a file outside the clone: track and untrack
/// refuse to change it.
#[cfg(unix)]
fn linked_gitattributes_are_not_written(command: &[&str]) {
    let (scenario, p) = one();
    let outside = scenario.dir.join("outside.txt");
    std::fs::write(&outside, "*.docx filter=zippy\nmine\n").unwrap();
    p.remove(".gitattributes");
    std::os::unix::fs::symlink(&outside, p.path.join(".gitattributes")).unwrap();
    let out = p.try_run(command);
    assert!(!out.ok() && out.stderr().contains("symbolic link"), "{out}");
    assert_eq!(std::fs::read_to_string(outside).unwrap(), "*.docx filter=zippy\nmine\n");
}

#[cfg(unix)]
cases! { linked_gitattributes_are_not_written:
    track => (&["zippy", "track", "*.odt"]),
    untrack => (&["zippy", "untrack", "*.docx"]),
}

/// Nor read: uninstall ends where the link names an endless device.
#[cfg(unix)]
#[test]
fn linked_gitattributes_are_not_read_by_uninstall() {
    let (_scenario, p) = one();
    p.remove(".gitattributes");
    std::os::unix::fs::symlink("/dev/zero", p.path.join(".gitattributes")).unwrap();
    crate::limits::within(10, || p.run(&["zippy", "uninstall", "--local"]));
}
