//! Checkout rebuilds documents on several threads by default, and reads and
//! compresses a part that several documents share once. Neither may change a
//! byte of any document.

use std::collections::BTreeSet;

use crate::framework::documents::Spec;
use crate::framework::zip::{DEFLATED, Part, Writer, deflate_level};
use crate::framework::*;

fn theme() -> Vec<u8> {
    let colors: String =
        (0..400).map(|i| format!("<color name='c{i}' value='{:06x}'/>", i * 7919 % 0xFF_FFFF)).collect();
    format!("<theme>{colors}</theme>").into()
}

fn docx(text: &str, level: i32, theme: &[u8]) -> Vec<u8> {
    let text = format!("<doc>{text}</doc>");
    let part = |name, data| Part { name, data, method: DEFLATED, level, attributes: 0 };
    Writer::default().write(&[
        part("[Content_Types].xml", b"<Types/>"),
        part("word/theme/theme1.xml", theme),
        part("word/document.xml", text.as_bytes()),
    ])
}

fn pushed_bytes(documents: &[(String, Vec<u8>)]) -> (Scenario, Client) {
    let documents = documents.iter().map(|(p, d)| (p.clone(), Spec::from(d.clone()))).collect();
    pushed(Pushed { documents, ..Pushed::default() })
}

fn check_out_all(p: &Client, env: &[(&str, &str)]) -> Output {
    let paths = p.documents("HEAD");
    paths.iter().for_each(|path| p.remove(path));
    p.cmd(&["checkout", "--"]).args(&paths.iter().map(String::as_str).collect::<Vec<_>>()).envs(env).run().check()
}

/// Without any setting the filter answers "delayed": it rebuilds on its
/// threads, and git collects later. With `ZIPPY_JOBS=1` it never does.
#[test]
fn rebuilt_in_parallel_by_default() {
    if std::thread::available_parallelism().map_or(1, std::num::NonZero::get) < 2 {
        println!("not tested: with one CPU the default is one document after another");
        return;
    }
    let (scenario, p) = pushed(Pushed::docs(&[("a.docx", "text"), ("b.docx", "text")]));
    let trace = scenario.dir.join("packets");
    let delayed = |env: &[(&str, &str)]| {
        let _ = std::fs::remove_file(&trace);
        check_out_all(&p, &[&[("GIT_TRACE_PACKET", trace.to_str().unwrap())], env].concat());
        assert_eq!(checks::worktree(&p), 2);
        String::from_utf8_lossy(&std::fs::read(&trace).unwrap()).matches("status=delayed").count()
    };
    assert_eq!(delayed(&[]), 2);
    assert_eq!(delayed(&[("ZIPPY_JOBS", "1")]), 0);
}

/// One theme in 18 documents, compressed at three levels, and another in 6:
/// every document comes back byte for byte.
fn shared_part_is_compressed_as_each_document_had_it(jobs: &str) {
    let theme = theme();
    let other: Vec<u8> = theme.iter().rev().copied().collect();
    let levels = [1, 6, 9];
    let packed: BTreeSet<_> = levels.iter().map(|l| deflate_level(&theme, *l)).collect();
    assert_eq!(packed.len(), 3, "the theme must show which level compressed it");
    let documents: Vec<(String, Vec<u8>)> = (0..24)
        .map(|i| {
            let text = format!("text {i} ").repeat(20);
            (format!("d{i}.docx"), docx(&text, levels[i % 3], if i % 4 == 0 { &other } else { &theme }))
        })
        .collect();
    let (_scenario, p) = pushed_bytes(&documents);
    let profiles: BTreeSet<_> = documents.iter().map(|(d, _)| p.pointer("HEAD", d)["PROFILE"].clone()).collect();
    assert!(profiles.len() >= 2, "level 6 and level 9 are two profiles: {profiles:?}");
    check_out_all(&p, &[("ZIPPY_JOBS", jobs)]);
    for (path, data) in &documents {
        assert!(p.read(path) == *data, "{path}");
    }
}

cases! { shared_part_is_compressed_as_each_document_had_it: one_job => ("1"), eight_jobs => ("8") }

/// Documents with over 64 MiB of parts are rebuilt one at a time while others
/// go on: all come back, and nothing waits for ever.
#[test]
fn several_very_large_documents() {
    let large = |i| docx(&format!("{i} paragraph ").repeat(6 << 20), 6, &theme());
    let mut documents: Vec<(String, Vec<u8>)> = (0..3).map(|i| (format!("large{i}.docx"), large(i))).collect();
    documents.push(("small.docx".into(), document("docx").images(1, 50_000, 0).bytes()));
    let (_scenario, p) = pushed_bytes(&documents);
    check_out_all(&p, &[("ZIPPY_JOBS", "8")]);
    for (path, data) in &documents {
        assert!(p.read(path) == *data, "{path}");
    }
}

/// The parts of six documents are missing, and no refspec asks for them: origin
/// is asked once, for all six.
#[test]
fn one_fetch_brings_the_parts_of_all_documents() {
    let names = ["a.docx", "b.docx", "c.docx", "d.docx", "e.docx", "f.docx"];
    let (scenario, ana) = pushed(Pushed::docs(&[("first.docx", "small")]));
    let ben = scenario.fresh_clone();
    for (seed, name) in names.iter().enumerate() {
        ana.add_document(name, document("docx").text(5, 100 + seed as u64));
    }
    ana.commit("six more");
    ana.push();
    // main alone, without the container; then the fetches are counted
    ben.run(&["config", "remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*", "refs/zippy"]);
    ben.run(&["fetch", "-q", "origin"]);
    let count = scenario::quoted(&scenario.dir.join("fetches"));
    let script = scenario.dir.join("count-fetches.sh");
    std::fs::write(&script, format!("echo x >> {count}\ngit upload-pack \"$@\"\n")).unwrap();
    ben.run(&["config", "remote.origin.uploadpack", &format!("sh {}", scenario::quoted(&script))]);
    let out = ben.cmd(&["merge", "-q", "--ff-only", "origin/main"]).env("ZIPPY_JOBS", "6").run().check();
    for name in names {
        assert!(ben.read(name) == ana.read(name), "{name}: {out}");
    }
    assert_eq!(std::fs::read_to_string(scenario.dir.join("fetches")).unwrap().lines().count(), 1, "{out}");
}
