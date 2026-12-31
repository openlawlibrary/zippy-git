//! What stands around zippy fails: git is missing, a file cannot be written,
//! another program holds a lock, git-lfs is not there. Each command says so,
//! ends with an error where the user has to act, and loses nothing.

#[cfg(unix)]
use crate::framework::tasks::make_executable;
use crate::framework::*;

fn one() -> (Scenario, Client) {
    pushed(Pushed::docs(&[("a.docx", "small")]))
}

// --- refs another program holds ---

const LOCAL: &str = "refs/zippy/local";
const STAGED: &str = "refs/zippy/staged";
const PARTS: &str = "refs/zippy/parts";

/// git's lock on a ref, as a program that was killed leaves it.
fn lock(p: &Client, name: &str) -> std::path::PathBuf {
    let path = p.path.join(".git").join(format!("{name}.lock"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "").unwrap();
    path
}

/// The new version is staged all the same, with a warning: only the ref that
/// keeps it from `git gc` is missing.
#[test]
fn staged_ref_is_locked() {
    let (scenario, p) = one();
    let lock = lock(&p, STAGED);
    p.write("b.docx", scenario.register(document("docx").text(3, 9)));
    let out = p.run(&["add", "b.docx"]);
    assert!(out.stderr().contains("could not protect 1 new document version(s)"), "{out}");
    std::fs::remove_file(lock).unwrap();
    p.commit("b");
    p.push();
    checks::worktree(&p);
}

/// After a commit the version moves to the ref of unpushed versions.
#[test]
fn local_ref_is_locked() {
    let (_scenario, p) = one();
    let lock = lock(&p, LOCAL);
    p.edit("a.docx");
    let out = p.run(&["zippy", "hook", "post-commit"]);
    checks::no_crash(&out);
    p.run(&["commit", "-q", "-m", "edited"]);
    let hook = p.try_run(&["zippy", "hook", "post-commit"]);
    let said = format!("could not update {LOCAL}: it kept changing");
    assert!(hook.stderr().contains(&said), "{hook}");
    std::fs::remove_file(lock).unwrap();
    p.push();
    checks::worktree(&p);
}

/// The ref that holds what was published: the push is refused, and works once
/// the lock is gone.
#[test]
fn parts_ref_is_locked() {
    let (scenario, p) = one();
    let before = scenario.origin.rev_parse("main").unwrap();
    p.edit_and_commit("a.docx", "edited");
    let lock = lock(&p, PARTS);
    let out = p.try_run(&["push", "origin", "main"]);
    assert!(!out.ok() && out.stderr().contains(&format!("could not update {PARTS}: it kept changing")), "{out}");
    checks::on_origin_at(&scenario, "main", &before);
    std::fs::remove_file(lock).unwrap();
    p.push();
    checks::fresh_clone(&scenario);
}

// --- git and git-lfs are missing ---

/// A PATH with nothing on it.
fn no_programs(scenario: &Scenario) -> std::path::PathBuf {
    let path = scenario.dir.join("no-programs");
    let _ = std::fs::create_dir(&path);
    path
}

/// Started without git (through the program's own name).
fn without_git(args: &[&str], code: i32, says: &str) {
    let (scenario, p) = one();
    let data = p.read("a.docx");
    let out = p.zippy(args).env("PATH", no_programs(&scenario)).run();
    checks::no_crash(&out);
    let said = out.stdout() + &out.stderr();
    assert!(out.code == code && said.contains(says), "{out}");
    assert!(p.read("a.docx") == data);
}

cases! { without_git:
    install => (&["install"], 1, "failed; nothing more was changed"),
    convert => (&["convert"], 1, "not inside a git repository"),
    checkout => (&["checkout"], 1, "not inside a git repository"),
    env => (&["env"], 0, "git-lfs     MISSING"),
}

/// PATH with git (as this test finds it) and without git-lfs.
#[cfg(unix)]
fn without_git_lfs(scenario: &Scenario) -> std::path::PathBuf {
    let bin = no_programs(scenario);
    let path = std::env::var_os("PATH").unwrap();
    for name in ["git", "sh", "cat", "mktemp", "rm"] {
        let program = std::env::split_paths(&path).map(|d| d.join(name)).find(|p| p.exists()).unwrap();
        std::os::unix::fs::symlink(program, bin.join(name)).unwrap();
    }
    bin
}

/// install says that images cannot be transferred; uninstall says that
/// git-lfs's own hooks are not back, and how to get them.
#[cfg(unix)]
#[test]
fn git_lfs_is_not_installed() {
    let (scenario, p) = one();
    let bin = without_git_lfs(&scenario);
    // git may find git-lfs in its own folder of programs
    let nowhere = scenario.dir.join("nowhere");
    let said = p.zippy(&["install"]).env("PATH", &bin).run().check().stdout();
    assert!(said.contains("git-lfs not found"), "{said}");
    p.write(".gitattributes", p.read_text(".gitattributes") + "*.png filter=lfs diff=lfs merge=lfs -text\n");
    let out = p.zippy(&["uninstall", "--local"]).env("PATH", &bin).env("GIT_EXEC_PATH", nowhere).run();
    // (git itself still runs its built-in commands)
    assert!(out.stdout().contains("could NOT be restored; run: git lfs update"), "{out}");
}

/// Two processes of git-lfs meet at the configuration file: tried again.
#[cfg(unix)]
#[test]
fn git_lfs_cannot_read_the_configuration_for_a_moment() {
    let (scenario, p) = pushed(Pushed::default());
    let content = p.document("a.docx").made().images[0].1.clone();
    let (bin, count) = (scenario.dir.join("bin"), scenario.dir.join("count"));
    std::fs::create_dir(&bin).unwrap();
    std::fs::write(scenario.dir.join("image"), &**content).unwrap();
    let (n, image) = (scenario::quoted(&count), scenario::quoted(&scenario.dir.join("image")));
    let script = format!(
        "#!/bin/sh\necho x >> {n}\nif [ $(wc -l < {n}) -lt 3 ]; then\n  \
         echo 'Permission denied' >&2; echo 'error processing config file' >&2; exit 2\nfi\nexec cat {image}\n"
    );
    std::fs::write(bin.join("git-lfs"), script).unwrap();
    make_executable(&bin.join("git-lfs"));
    env::remove_all(&p.path.join(".git/lfs/objects"));
    let pointer = p.pointer_text("HEAD", "a.docx");
    let out = p.zippy(&["smudge", "a.docx"]).env("PATH", crate::robustness::path_with(&bin)).input(pointer).run();
    assert!(out.out == p.read("a.docx"), "{out}");
    assert_eq!(std::fs::read_to_string(count).unwrap().lines().count(), 3);
}

/// `GIT_LFS_SKIP_SMUDGE` makes git-lfs answer with its pointer: said in the
/// report. An image in the local store that was damaged is not used.
#[test]
fn images_that_cannot_be_used() {
    let (_scenario, p) = pushed(Pushed::default());
    let image = p.document("a.docx").made().images[0].1.clone();
    let stored = p.path.join(".git").join(checks::lfs_path(&sha256(&**image)));
    let _ = std::fs::remove_file(&stored); // git-lfs may have made it read-only
    for damaged in [&image[1..], &vec![b'x'; image.len()]] {
        std::fs::write(&stored, damaged).unwrap();
        let out = p
            .cmd(&["zippy", "smudge", "a.docx"])
            .env("GIT_LFS_SKIP_SMUDGE", "1")
            .input(p.pointer_text("HEAD", "a.docx"))
            .run()
            .check();
        assert!(git::is_pointer(&out.out) && out.stderr().contains("GIT_LFS_SKIP_SMUDGE is set"), "{out}");
    }
    assert!(p.read_text("zippy_smudge.log").contains("is corrupt; fetching it again"));
}

// --- setting up a repository ---

/// The next filter run sets the repository up again.
fn set_up_again(p: &Client) -> Output {
    p.run(&["config", "--unset", "zippy.setup"]);
    p.run(&["zippy", "install", "--local"])
}

/// Hooks of an earlier version that no longer do anything are removed;
/// somebody else's of that name stay.
#[test]
fn hooks_no_longer_used_are_removed() {
    let (_scenario, p) = one();
    p.install_hook("post-rewrite", "# git-zippy hook (post-rewrite)\n");
    p.install_hook("pre-auto-gc", "exit 0\n");
    let said = set_up_again(&p).stdout();
    assert!(said.contains("post-rewrite: removed (no longer used)"), "{said}");
    let hooks = p.path.join(".git/hooks");
    assert!(!hooks.join("post-rewrite").exists() && hooks.join("pre-auto-gc").exists());
}

/// Something at a hook's place that is no file: said for that hook, and the
/// rest is set up.
#[test]
fn hooks_that_cannot_be_written() {
    let (_scenario, p) = one();
    let hooks = p.path.join(".git/hooks");
    std::fs::remove_file(hooks.join("pre-push")).unwrap();
    std::fs::create_dir(hooks.join("pre-push")).unwrap();
    let said = set_up_again(&p).stdout();
    assert!(said.contains("pre-push: left alone") && said.contains("post-commit: updated"), "{said}");
    let out = p.run(&["zippy", "install", "--local", "--force"]).stdout();
    assert!(out.contains("pre-push: NOT installed: cannot write"), "{out}");
    let said = p.run(&["zippy", "uninstall", "--local"]).stdout();
    assert!(said.contains("pre-push: not ours, left alone") && said.contains("post-commit: removed"), "{said}");
    std::fs::remove_dir(hooks.join("pre-push")).unwrap();
    let said = p.run(&["zippy", "uninstall", "--local"]).stdout();
    assert!(said.contains("pre-push: none"), "{said}");
}

/// The configuration is locked: the repository is not marked as set up.
#[test]
fn configuration_is_locked() {
    let (_scenario, p) = one();
    p.run(&["config", "--unset", "zippy.setup"]);
    p.run(&["config", "--unset-all", "transfer.hideRefs"]);
    let lock = p.path.join(".git/config.lock");
    std::fs::write(&lock, "").unwrap();
    p.edit("a.docx");
    std::fs::remove_file(&lock).unwrap();
    assert!(!p.succeeds(&["config", "zippy.setup"]));
    let out = p.run(&["zippy", "smudge", "a.docx"]);
    checks::no_crash(&out);
    p.edit("a.docx");
    assert!(p.succeeds(&["config", "zippy.setup"]) && p.git(&["config", "transfer.hideRefs"]).contains("refs/zippy"));
}

/// The global configuration cannot be written.
#[test]
fn install_cannot_write_the_configuration() {
    let (scenario, p) = one();
    let config = scenario.dir.join("no/such/folder/gitconfig");
    let out = p.zippy(&["install"]).env("GIT_CONFIG_GLOBAL", config).run();
    assert!(out.code == 1 && out.stderr().contains("nothing more was changed"), "{out}");
}

/// .git/info/exclude keeps the logs out of commits. One without a last line
/// end gets one; something that is no file is left alone.
#[test]
fn exclude_file() {
    let (_scenario, p) = one();
    let path = p.path.join(".git/info/exclude");
    std::fs::write(&path, "mine").unwrap();
    set_up_again(&p);
    set_up_again(&p);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "mine\nzippy_*.log\n");
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    set_up_again(&p);
    assert!(path.is_dir());
}

// --- commands ---

/// git refuses the path: its reason is shown.
fn path_outside_the_repository(command: &str) {
    let (_scenario, p) = one();
    let out = p.try_run(&["zippy", command, "../../elsewhere"]);
    checks::no_crash(&out);
    let said = out.stderr();
    assert!(out.code == 1 && said.contains(&format!("git zippy {command}: ")) && said.contains("outside"), "{out}");
}

cases! { path_outside_the_repository: checkout => ("checkout"), convert => ("convert") }

/// Another git command holds the index: git says so, and nothing is reported
/// as done.
#[test]
fn index_is_locked() {
    let (scenario, p) = one();
    let (plain, data) = (scenario.config_without_zippy(), p.read("a.docx"));
    p.write("b.docx", document("docx").text(3, 9).bytes());
    p.cmd(&["add", "b.docx"]).env("GIT_CONFIG_GLOBAL", &plain).run().check();
    p.write("a.docx", p.pointer_text("HEAD", "a.docx"));
    let lock = p.path.join(".git/index.lock");
    std::fs::write(&lock, "").unwrap();
    let out = p.try_run(&["zippy", "convert"]);
    assert!(!out.ok() && out.stderr().contains("index.lock") && !out.stdout().contains("converted"), "{out}");
    let out = p.try_run(&["zippy", "checkout"]);
    assert!(!out.ok() && out.stdout().contains("restored 0 of 1 document(s)"), "{out}");
    std::fs::remove_file(&lock).unwrap();
    p.run(&["checkout", "--", "a.docx"]);
    assert!(p.read("a.docx") == data);
}

/// .gitattributes is a folder.
#[test]
fn attributes_cannot_be_written() {
    let (_scenario, p) = one();
    p.remove(".gitattributes");
    std::fs::create_dir(p.path.join(".gitattributes")).unwrap();
    for command in ["track", "untrack"] {
        let out = p.try_run(&["zippy", command, "*.docx"]);
        checks::no_crash(&out);
        assert!(out.code == 1 && out.stderr().contains(&format!("git zippy {command}: ")), "{out}");
    }
}

/// The document cannot be read to its end, or the pointer not written: the
/// filter fails, so git stages nothing.
#[cfg(target_os = "linux")]
fn clean_with(redirect: &str) {
    let (_scenario, p) = one();
    let exe = env::ENV.bin.join(env::EXE);
    let line = format!("exec {} clean a.docx {redirect}", scenario::quoted(&exe));
    let out = p.program("sh").args(&["-c", &line]).run();
    checks::no_crash(&out);
    assert!(out.code == 1 && out.out.is_empty(), "{out}");
}

#[cfg(target_os = "linux")]
cases! { clean_with: unreadable_input => ("< ."), full_disk => ("< a.docx > /dev/full") }

/// The single-file filter: each failure is an exit code git acts on.
#[test]
fn single_file_clean_fails() {
    let (scenario, p) = one();
    let out = p.zippy(&["clean", "new.docx"]).input(p.pointer_text("HEAD", "a.docx")).run();
    checks::no_crash(&out);
    assert!(out.code == 1 && out.stderr().contains("git-zippy clean: "), "{out}");
    // a folder at the place of the object's folder: nothing can be stored
    let objects = scenario.dir.join("objects");
    std::fs::write(&objects, "no folder").unwrap();
    let data = document("docx").text(3, 77).bytes();
    let out =
        p.zippy(&["clean", "new.docx"]).env("GIT_DIR", ".git").env("GIT_OBJECT_DIRECTORY", &objects).input(data).run();
    checks::no_crash(&out);
    assert!(out.code == 1 && out.stderr().contains("failed to clean new.docx"), "{out}");
}

// --- the long-running filter ---

/// A request from a later git that this filter does not know gets an error,
/// and the filter goes on; at the end of the input it ends well. Files that a
/// killed filter left behind a day ago are removed, newer ones are not.
#[test]
fn unknown_request_and_old_files() {
    let (_scenario, p) = one();
    let folders = [("zippy-delayed-1", 48), ("zippy-delayed-2", 1), ("another-3", 48)].map(|(name, hours)| {
        let path = p.path.join(".git").join(name);
        std::fs::create_dir(&path).unwrap();
        let past = std::time::SystemTime::now() - std::time::Duration::from_secs(hours * 3600);
        #[cfg(unix)]
        std::fs::File::open(&path).unwrap().set_modified(past).unwrap();
        #[cfg(windows)]
        set_folder_time(&path, past);
        path
    });
    let packet = |s: &str| format!("{:04x}{s}", s.len() + 4);
    let request = ["command=later\n", "pathname=a.docx\n"].map(packet).concat() + "0000" + &packet("data") + "0000";
    // nothing was delayed: the list of finished documents is empty
    let list = packet("command=list_available_blobs\n") + "0000";
    let input =
        packet("git-filter-client\n") + &packet("version=2\n") + "0000" + &packet("capability=clean\n") + "0000";
    let out = p.zippy(&["filter-process"]).input(input + &request + &list + &request).run().check();
    assert_eq!(out.stdout().matches("status=error").count(), 2, "{out}");
    assert_eq!(out.stdout().matches("status=success").count(), 1, "{out}");
    assert_eq!(folders.map(|f| f.exists()), [false, true, true]);
}

#[cfg(windows)]
fn set_folder_time(path: &std::path::Path, time: std::time::SystemTime) {
    use std::os::windows::fs::OpenOptionsExt;
    // FILE_FLAG_BACKUP_SEMANTICS opens a folder
    let f = std::fs::File::options().write(true).custom_flags(0x0200_0000).open(path).unwrap();
    f.set_modified(time).unwrap();
}

/// git-zippy was removed and its hooks are still there: a commit goes through
/// with a note, a push stops and says how to go on. Without the hooks it works.
#[test]
fn hooks_outlive_the_program() {
    let (scenario, p) = one();
    let hook = |name: &str| p.path.join(".git/hooks").join(name);
    let gone = "/no such folder/it's $HOME/git-zippy";
    for name in ["post-commit", "pre-push"] {
        let text = std::fs::read_to_string(hook(name)).unwrap();
        let line = text.lines().find(|line| line.starts_with("program=")).unwrap();
        let quoted = format!("program='{}'", gone.replace('\'', "'\"'\"'"));
        std::fs::write(hook(name), text.replace(line, &quoted)).unwrap();
    }
    let before = p.head();
    p.write("notes.txt", "a text file");
    p.run(&["add", "notes.txt"]);
    let out = p.run(&["commit", "-q", "-m", "notes"]);
    assert!(out.stderr().contains(&format!("git-zippy was not found at {gone}")), "{out}");

    let said = p.push_rejected(&["main"]).stderr();
    for part in [gone, "git zippy install", "hooks/pre-push and the hook post-commit", "git lfs update"] {
        assert!(said.contains(part), "{part}: {said}");
    }
    checks::on_origin_at(&scenario, "main", &before);

    ["post-commit", "pre-push"].iter().for_each(|name| std::fs::remove_file(hook(name)).unwrap());
    p.push();
    checks::on_origin(&scenario, "main");
}

// --- locks at the moment a ref becomes empty ---

/// Everything staged is committed, everything committed is pushed: the refs
/// that kept it go away, unless another program holds them. Then they stay
/// until the next time.
#[test]
fn refs_that_are_no_longer_needed_are_locked() {
    let (scenario, p) = one();
    p.edit("a.docx");
    p.write("b.docx", scenario.register(document("docx").text(3, 9)));
    p.run(&["add", "b.docx"]);
    let staged = lock(&p, STAGED);
    p.run(&["commit", "-q", "-m", "a alone", "a.docx"]); // one of two versions leaves
    p.run(&["commit", "-q", "-m", "b"]); // both
    assert!(p.rev_parse(STAGED).is_some());
    std::fs::remove_file(staged).unwrap();
    p.run(&["zippy", "hook", "post-commit"]);
    assert!(p.rev_parse(STAGED).is_none());

    let local = lock(&p, LOCAL);
    let out = p.try_run(&["push", "origin", "main"]);
    checks::no_crash(&out);
    assert!(p.rev_parse(LOCAL).is_some());
    std::fs::remove_file(local).unwrap();
    p.push();
    p.run(&["zippy", "sync"]);
    assert!(p.rev_parse(LOCAL).is_none());
    checks::fresh_clone(&scenario);
}

/// The ref that follows the origin's container cannot be moved after a push
/// that worked: a warning, and the next fetch moves it.
#[test]
fn tracking_ref_is_locked() {
    let (scenario, p) = one();
    p.edit_and_commit("a.docx", "edited");
    let track = "refs/zippy-remotes/origin/parts";
    let held = p.rev_parse(track);
    let lock = lock(&p, track);
    let out = p.try_run(&["push", "origin", "main"]);
    checks::no_crash(&out);
    assert_eq!(p.rev_parse(track), held);
    std::fs::remove_file(lock).unwrap();
    p.push();
    p.run(&["fetch"]);
    assert_eq!(p.rev_parse(track), scenario.origin.rev_parse(PARTS));
    checks::fresh_clone(&scenario);
}

/// What a fetch brought is held by a ref of this clone; when that one is
/// locked, by the next command.
#[test]
fn fetched_container_is_held_later() {
    let (scenario, p) = one();
    let other = scenario.fresh_clone();
    other.edit_and_commit("a.docx", "edited");
    other.push();
    p.run(&["fetch", "-q"]);
    let theirs = other.pointer("HEAD", "a.docx")["TREE"].clone();
    let lock = lock(&p, PARTS);
    checks::no_crash(&p.try_run(&["zippy", "hook", "post-commit"]));
    assert!(!crate::local_ref::holds(&p, PARTS, &theirs));
    std::fs::remove_file(lock).unwrap();
    p.run(&["zippy", "hook", "post-commit"]);
    assert!(crate::local_ref::holds(&p, PARTS, &theirs));
}

/// A linked worktree whose folder was moved by hand: git goes on working in
/// it, and what is staged there is protected as before.
#[test]
fn worktree_moved_by_hand() {
    let (scenario, p) = one();
    let (before, after) = (scenario.dir.join("wt"), scenario.dir.join("moved"));
    p.run(&["worktree", "add", "-q", before.to_str().unwrap()]);
    std::fs::rename(&before, &after).unwrap();
    let moved = after.to_str().unwrap();
    std::fs::write(after.join("b.docx"), document("docx").text(3, 9).bytes()).unwrap();
    p.run(&["-C", moved, "add", "b.docx"]);
    let tree = git::fields(&p.run(&["-C", moved, "cat-file", "blob", ":b.docx"]).out)["TREE"].clone();
    p.run(&["-C", moved, "zippy", "hook", "post-commit"]);
    assert!(p.git(&["ls-tree", "-r", "-d", STAGED]).contains(&tree));
}

// --- parts that cannot be had ---

/// git cannot be started when parts are missing.
#[test]
fn parts_cannot_be_fetched_without_git() {
    let (scenario, p) = one();
    let text = tasks::rewrite_pointer(&p.pointer_text("HEAD", "a.docx"), &[("TREE", Some(&"1".repeat(40)))]);
    let out = p.zippy(&["smudge", "a.docx"]).env("PATH", no_programs(&scenario)).input(&text).run();
    checks::no_crash(&out);
    assert!(out.out == text && out.stderr().contains("fetching refs/zippy/parts from origin failed"), "{out}");
}

/// git-lfs gives other content than the pointer names.
#[cfg(unix)]
#[test]
fn git_lfs_gives_other_content() {
    let (scenario, p) = pushed(Pushed::default());
    let bin = scenario.dir.join("bin");
    std::fs::create_dir(&bin).unwrap();
    std::fs::write(bin.join("git-lfs"), "#!/bin/sh\necho other content\n").unwrap();
    make_executable(&bin.join("git-lfs"));
    env::remove_all(&p.path.join(".git/lfs/objects"));
    let pointer = p.pointer_text("HEAD", "a.docx");
    let out = p.zippy(&["smudge", "a.docx"]).env("PATH", crate::robustness::path_with(&bin)).input(&pointer).run();
    assert!(out.out == pointer && out.stderr().contains("could not be fetched"), "{out}");
}

/// A folder is where an image belongs in the local store: the document is
/// stored whole, and comes back.
#[test]
fn image_cannot_be_stored() {
    let (scenario, p) = pushed(Pushed::default());
    let new = document("docx").images(1, 700, 5);
    let path = p.path.join(".git").join(checks::lfs_path(&sha256(&**new.images[0].1)));
    std::fs::create_dir_all(path.join("in the way")).unwrap();
    let data = new.bytes();
    p.write("b.docx", scenario.register(new));
    let out = p.run(&["add", "b.docx"]);
    assert!(out.stderr().contains("b.docx: stored whole"), "{out}");
    p.remove("b.docx");
    p.run(&["checkout-index", "b.docx"]);
    assert!(p.read("b.docx") == data);
}

/// The process that rebuilds a part from its corrections, given anything else.
#[test]
fn rebuild_process_with_bad_input() {
    let (_scenario, p) = one();
    for (input, code) in
        [(&b""[..], 2), (b"1234567", 2), (b"\xff\0\0\0\0\0\0\0short", 2), (b"\x01\0\0\0\0\0\0\0a no corrections", 1)]
    {
        let out = p.zippy(&["preflate-recreate", "1000000"]).input(input).run();
        assert!(out.code == code && out.out.is_empty() && (code == 2 || !out.stderr().is_empty()), "{out}");
    }
}

/// The single-file filters without a file name, and where there is no working
/// tree or no repository at all.
#[test]
fn filters_by_hand_anywhere() {
    let (scenario, p) = one();
    let (pointer, data) = (p.pointer_text("HEAD", "a.docx"), p.read("a.docx"));
    let smudge = |folder: &std::path::Path| {
        let out = p.zippy(&["smudge"]).input(&pointer).env("GIT_CEILING_DIRECTORIES", &scenario.dir.path);
        out.env("GIT_DIR", folder).run().check()
    };
    assert!(smudge(&p.path.join(".git")).out == data);
    assert!(smudge(&scenario.origin.path).out == data, "a bare repository has the parts too");
    let nowhere = smudge(&scenario.dir.join("nowhere"));
    checks::no_crash(&nowhere);
    assert!(nowhere.out == pointer && nowhere.stderr().contains("<unknown>"), "{nowhere}");
}
