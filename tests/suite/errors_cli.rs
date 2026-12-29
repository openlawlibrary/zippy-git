//! `git zippy` with wrong arguments, in the wrong place, or fed garbage: each
//! ends with a reason and a non-zero exit (2 for usage), never with a crash or
//! a hang. Commands that only read work anywhere.

use crate::framework::*;

/// A folder in no repository.
fn outside() -> (TestDir, Repo) {
    let dir = TestDir::new();
    let path = dir.join("nowhere");
    std::fs::create_dir(&path).unwrap();
    let repo = Repo::new(path);
    repo.set_env("GIT_CEILING_DIRECTORIES", &*dir.path);
    (dir, repo)
}

fn zippy(args: &[&str]) -> Vec<String> {
    std::iter::once("zippy").chain(args.iter().copied()).map(String::from).collect()
}

#[track_caller]
fn git_zippy(repo: &Repo, args: &[&str]) -> Output {
    let args = zippy(args);
    let out = repo.try_run(&args.iter().map(String::as_str).collect::<Vec<_>>());
    checks::no_crash(&out);
    out
}

fn bad_arguments(args: &[&str], code: i32) {
    let (_scenario, p) = pushed(Pushed::default());
    let out = git_zippy(&p, args);
    assert_eq!(out.code, code, "{out}");
    assert!(!out.stderr().trim().is_empty(), "a failure must say why");
}

cases! { bad_arguments:
    unknown_command => (&["no-such-command"], 2),
    nothing => (&[], 2),
    hook_without_a_name => (&["hook"], 2),
    unknown_hook => (&["hook", "no-such-hook"], 2),
    track_option => (&["track", "--no-such-option"], 2),
    verify_two_revisions => (&["verify", "HEAD", "extra"], 2),
    sync_two_remotes => (&["sync", "origin", "extra"], 2),
    prune_option => (&["prune", "--bogus"], 2),
    install_option => (&["install", "--bogus"], 2),
    uninstall_option => (&["uninstall", "--bogus", "--local"], 2),
    checkout_unknown_path => (&["checkout", "no/such/path"], 1),
    untrack_nothing => (&["untrack"], 2),
    install_old_option => (&["install", "--python"], 2),
    clean_without_a_path => (&["clean"], 1),
}

/// Refused with a message, and nothing written to the current folder.
fn needs_a_repository(args: &[&str]) {
    let (_dir, nowhere) = outside();
    let out = git_zippy(&nowhere, args);
    assert!(!out.ok() && !out.stderr().trim().is_empty(), "{out}");
    assert_eq!(std::fs::read_dir(&nowhere.path).unwrap().count(), 0);
}

cases! { needs_a_repository:
    verify => (&["verify"]),
    verify_head => (&["verify", "HEAD"]),
    sync => (&["sync"]),
    prune => (&["prune"]),
    track => (&["track", "*.docx"]),
    untrack => (&["untrack", "*.docx"]),
    checkout => (&["checkout"]),
    hook => (&["hook", "post-commit"]),
    install_local => (&["install", "--local"]),
}

fn works_anywhere(args: &[&str]) {
    let (_dir, nowhere) = outside();
    let out = git_zippy(&nowhere, args).check();
    assert_ne!(out.stdout().trim(), "");
}

cases! { works_anywhere: env => (&["env"]), version => (&["version"]) }

/// Asked for, the usage text goes to standard output with exit 0. (`git zippy
/// --help` is answered by git itself.)
fn help(option: &str) {
    let (_dir, nowhere) = outside();
    let out = nowhere.zippy(&[option]).run().check();
    for says in ["Usage: git zippy <COMMAND>", "\n  install ", "clean, smudge, filter-process, hook"] {
        assert!(out.stdout().contains(says), "{out}");
    }
    assert_eq!(out.stderr(), "");
}

cases! { help: command => ("help"), long_option => ("--help"), short_option => ("-h") }

/// Each command explains itself, asked either way.
#[test]
fn help_for_one_command() {
    let (_dir, nowhere) = outside();
    let commands = [
        "install",
        "uninstall",
        "track",
        "untrack",
        "checkout",
        "convert",
        "env",
        "profiles",
        "verify",
        "sync",
        "prune",
        "version",
    ];
    for command in commands {
        let asked = git_zippy(&nowhere, &[command, "--help"]).check();
        assert!(asked.stdout().contains(&format!("Usage: git zippy {command}")), "{asked}");
        assert_eq!(asked.stdout(), git_zippy(&nowhere, &["help", command]).check().stdout());
    }
}

/// A wrong command line is answered with what is wrong, how it should look and
/// where to read more. Control characters in it do not reach the terminal.
#[test]
fn a_wrong_command_line_is_explained() {
    let (_dir, nowhere) = outside();
    let out = git_zippy(&nowhere, &["trakc"]);
    assert!(out.stderr().contains("'track'") && out.stderr().contains("try 'git zippy help'"), "{out}");
    let out = git_zippy(&nowhere, &["prune", "a\x1b[31mb"]);
    assert!(out.stderr().contains("a\\x1b[31mb") && out.stderr().contains("Usage: git zippy prune"), "{out}");
}

/// git may call the filters for any file name; none is taken for an option.
#[test]
fn a_file_named_like_an_option() {
    let (_scenario, p) = pushed(Pushed::default());
    for name in ["--help", "-x.docx", "-"] {
        let clean = p.zippy(&["clean", name]).input(p.read("a.docx")).run().check();
        assert!(clean.stdout().starts_with("ZIPPY-POINTER"), "{name}: {clean}");
        let smudge = p.zippy(&["smudge", name]).input(&clean.out).run().check();
        assert!(smudge.out == p.read("a.docx"), "{name}");
    }
}

/// clean refuses and prints nothing; smudge passes the pointer through and
/// reports it.
#[test]
fn filters_run_by_hand_outside_a_repository() {
    let (_dir, nowhere) = outside();
    let (_scenario, p) = pushed(Pushed::default());
    let clean = nowhere.zippy(&["clean", "a.docx"]).input(p.read("a.docx")).run();
    checks::no_crash(&clean);
    assert!(clean.code == 1 && clean.out.is_empty(), "{clean}");
    let pointer = p.pointer_text("HEAD", "a.docx");
    let smudge = nowhere.zippy(&["smudge", "a.docx"]).input(&pointer).run().check();
    checks::no_crash(&smudge);
    assert!(smudge.out == pointer);
    assert!(smudge.stderr().contains("a.docx"));
}

/// The long-running filter fed something that is not git's protocol: exits
/// with a message, writes nothing to stdout, does not hang.
fn filter_rejects_a_bad_protocol(data: &[u8]) {
    let (_scenario, p) = pushed(Pushed::default());
    let out = p.zippy(&["filter-process"]).input(data).run();
    checks::no_crash(&out);
    assert!(!out.ok() && !out.stderr().trim().is_empty() && out.out.is_empty(), "{out}");
}

cases! { filter_rejects_a_bad_protocol:
    empty => (b""),
    no_packets => (b"garbage\n"),
    no_version => (b"0016git-filter-client\n0000"),
    unknown_version => (b"0016git-filter-client\n000fversion=9\n0000"),
    cut_short => (b"0016git-filter-client\n000eversion=2\n00"),
    length_past_the_end => (&[&b"ffff"[..], &[b'x'; 100]].concat()),
    length_below_4 => (b"0003"),
}

/// git dies while it sends a document: the filter ends without hanging and
/// without touching the index or refs.
#[test]
fn filter_input_cut_short() {
    let (_scenario, p) = pushed(Pushed::default());
    let refs = p.git(&["for-each-ref"]);
    let packet = |s: &[u8]| [format!("{:04x}", s.len() + 4).as_bytes(), s].concat();
    let end = b"0000".to_vec();
    let stream = [
        packet(b"git-filter-client\n"),
        packet(b"version=2\n"),
        end.clone(),
        packet(b"capability=clean\n"),
        packet(b"capability=smudge\n"),
        end.clone(),
        packet(b"command=clean\n"),
        packet(b"pathname=a.docx\n"),
        end,
        packet(&p.read("a.docx")[..5000]), // and no end
    ]
    .concat();
    let out = p.zippy(&["filter-process"]).input(stream).run();
    checks::no_crash(&out);
    assert!(!out.ok());
    assert_eq!(p.git(&["for-each-ref"]), refs);
    checks::status_clean(&p);
}

fn verify_of_a_bad_revision(rev: &str) {
    let (_scenario, p) = pushed(Pushed::default());
    let out = git_zippy(&p, &["verify", rev]);
    assert!(!out.ok() && !out.stderr().trim().is_empty(), "{out}");
}

cases! { verify_of_a_bad_revision:
    unknown_name => ("no-such-rev"),
    before_the_first_commit => ("HEAD~5"),
    zeros => (&"0".repeat(40)),
    a_file => ("HEAD:a.docx"),
}

/// As a check on the server.
#[test]
fn verify_in_the_bare_origin() {
    let (scenario, _p) = pushed(Pushed::default());
    for args in [&["verify", "main"][..], &["verify"]] {
        let said = git_zippy(&scenario.origin, args).check().stdout();
        assert!(said.contains("1 pointer(s)") && said.contains("0 problem(s)"), "{said}");
    }
}

#[test]
fn sync_to_an_unknown_remote() {
    let (_scenario, p) = pushed(Pushed::default());
    let refs = p.git(&["for-each-ref", "refs/zippy/"]);
    let out = git_zippy(&p, &["sync", "no-such-remote"]);
    assert!(out.code == 1 && out.stderr().contains("no-such-remote"), "{out}");
    assert_eq!(p.git(&["for-each-ref", "refs/zippy/"]), refs);
}

#[test]
fn sync_and_prune_with_nothing_to_do() {
    let (_scenario, p) = pushed(Pushed::default());
    let refs = p.git(&["for-each-ref", "refs/zippy/"]);
    p.run(&["zippy", "sync"]);
    assert!(p.git(&["zippy", "prune"]).contains("0 parts tree(s) dropped"));
    assert_eq!(p.git(&["for-each-ref", "refs/zippy/"]), refs);
}

#[test]
fn untrack_a_pattern_never_tracked() {
    let (_scenario, p) = pushed(Pushed::default());
    let before = p.read(".gitattributes");
    let said = p.run(&["zippy", "untrack", "*.never"]).stdout();
    assert!(said.contains("not tracked"), "{said}");
    assert!(p.read(".gitattributes") == before);
}

/// Where the filter is not configured, `git zippy checkout` names the command
/// that fixes it instead of writing pointer text over files.
#[test]
fn zippy_checkout_without_the_filter() {
    let (scenario, p) = pushed(Pushed::default());
    let before = p.read("a.docx");
    let out = p.cmd(&["zippy", "checkout"]).env("GIT_CONFIG_GLOBAL", scenario.config_without_zippy()).run();
    checks::no_crash(&out);
    assert!(out.code == 1 && out.stderr().contains("git zippy install"), "{out}");
    assert!(p.read("a.docx") == before);
}
