//! `cargo perf` itself (benches/perf/): it has to notice what became slower,
//! and only that, and its documents have to be like the ones people have.

#[path = "../../benches/perf/compare.rs"]
#[allow(dead_code, reason = "The table is printed by cargo perf")]
mod compare;
#[path = "../../benches/perf/documents.rs"]
#[allow(dead_code, reason = "cargo perf also takes a folder")]
mod documents;
#[path = "../../benches/perf/session.rs"]
mod session;

use std::collections::BTreeMap;

use crate::framework::Repo;
use crate::framework::env::{ENV, EXE, TestDir};
use compare::{Measured, Runs, STEPS, compare, json, regressed, table};
use session::{Installed, Material};

/// One session in which every step took this long and this much memory.
fn runs(sessions: &[(f64, f64)]) -> Runs {
    sessions.iter().map(|&(seconds, mb)| [Measured { seconds, memory: Some(mb) }; STEPS.len()]).collect()
}

#[track_caller]
fn judged(old: (f64, f64), new: (f64, f64)) -> bool {
    regressed(&compare(&runs(&[old]), &runs(&[new])), 20.0)
}

#[test]
fn over_the_limit_is_a_regression() {
    assert!(judged((1.0, 50.0), (1.21, 50.0)), "21% slower");
    assert!(!judged((1.0, 50.0), (1.19, 50.0)), "19% slower");
    assert!(!judged((1.0, 50.0), (0.5, 50.0)), "faster");
    assert!(judged((1.0, 50.0), (1.0, 61.0)), "22% more memory");
    assert!(!judged((1.0, 50.0), (1.0, 59.0)), "18% more memory");
}

/// 5 ms are half of nothing, and the same for a few megabytes.
#[test]
fn a_tiny_difference_is_none() {
    assert!(!judged((0.010, 50.0), (0.015, 50.0)));
    assert!(judged((0.010, 50.0), (0.021, 50.0)));
    assert!(!judged((1.0, 10.0), (1.0, 14.0)));
}

/// Another program that needs the processor for a moment is no regression.
#[test]
fn the_fastest_run_counts() {
    let old = runs(&[(1.0, 50.0), (1.1, 50.0)]);
    assert!(!regressed(&compare(&old, &runs(&[(9.0, 50.0), (1.05, 50.0)])), 20.0));
    assert!(regressed(&compare(&old, &runs(&[(1.3, 50.0), (1.4, 50.0)])), 20.0));
}

#[test]
fn what_is_shown_and_saved() {
    let mut new = runs(&[(1.0, 50.0)]);
    new[0][3].seconds = 1.5;
    new[0][4].memory = None;
    let lines = compare(&runs(&[(1.0, 50.0)]), &new);
    let shown = table(&lines, 20.0);
    assert_eq!(shown.matches("**slower**").count(), 1, "{shown}");
    assert!(shown.contains("| checkout | 1.000 s | 1.500 s | +50% | 50 MB | 50 MB | **slower** |"), "{shown}");
    let saved = json(&lines, &[("system", "linux".into())]);
    assert_eq!(saved.lines().count(), STEPS.len());
    assert_eq!(
        saved.lines().nth(4).unwrap(),
        "{\"system\": \"linux\", \"step\": \"verify\", \"old_s\": 1.0000, \"new_s\": 1.0000, \"ratio\": 1.000, \
         \"old_mb\": 50.0, \"new_mb\": null}"
    );
}

/// Documents no profile matches take ten times as long to add, and would hide
/// everything else. So each imitated program has to be recognised.
#[test]
fn the_documents_are_like_real_ones() {
    let dir = TestDir::new();
    let repo = Repo::init(dir.join("r"));
    let mut found = BTreeMap::new();
    for (name, data) in documents::ordinary(50) {
        let pointer = repo.zippy(&["clean", &name]).input(data).run().check().stdout();
        assert!(!pointer.contains(" deflate=") && !pointer.contains(" preflate="), "{name}: {pointer}");
        let profile = pointer.lines().find(|l| l.starts_with("PROFILE ")).unwrap().to_string();
        *found.entry(profile).or_insert(0) += 1;
    }
    assert_eq!(found.len(), 4, "Word, SharePoint, plain zlib and zip -9: {found:?}");
    assert!(found["PROFILE zlib-6-7-15-0+tune8.4.258.32+full"] > 35, "most are by Word: {found:?}");
    let unknown = documents::unknown();
    let last = unknown.len() - 1;
    for (i, (name, data)) in unknown.into_iter().enumerate() {
        let pointer = repo.zippy(&["clean", &name]).input(data).run().check().stdout();
        let way = if i == last { " preflate=" } else { " deflate=" };
        assert!(pointer.contains(way), "{name}: no{way}: {pointer}");
    }
}

/// The names of somebody's own documents appear nowhere.
#[test]
fn own_documents_lose_their_names() {
    let dir = TestDir::new();
    std::fs::create_dir(dir.join("secret")).unwrap();
    for name in ["a.docx", "b.ODT", "c.txt", "d.epub", "secret/e.docx"] {
        std::fs::write(dir.join(name), name).unwrap();
    }
    let names = |count| documents::from_folder(&dir, count).into_iter().map(|(name, _)| name).collect::<Vec<_>>();
    assert_eq!(
        names(9),
        ["documents/00/00000.docx", "documents/01/00001.odt", "documents/02/00002.epub", "documents/03/00003.docx"]
    );
    assert_eq!(names(2).len(), 2);
}

/// The whole session, twice with the same program.
#[test]
fn a_session_measures_every_step() {
    let program = Installed::new(&ENV.bin.join(EXE));
    let material = Material::new(documents::ordinary(3));
    let (times, tree) = program.session(&material);
    assert!(times.iter().all(|m| m.seconds > 0.0 && m.memory.is_some() == cfg!(target_os = "linux")), "{times:?}");
    assert_eq!(program.session(&material).1, tree, "the same program writes the same pointers");
}

/// The slower program waits before `verify`, so that step
/// has to be marked and no other can be sure to be.
#[test]
#[cfg(unix)]
fn a_slower_program_is_noticed() {
    let dir = TestDir::new();
    let real = ENV.bin.join(EXE);
    let slow = dir.join("slow");
    let script = format!("#!/bin/sh\n[ \"$1\" != verify ] || sleep 1\nexec '{}' \"$@\"\n", real.display());
    std::fs::write(&slow, script).unwrap();
    crate::framework::tasks::make_executable(&slow);

    let material = Material::new(documents::ordinary(3));
    let old = Installed::new(&real).session(&material).0;
    let new = Installed::new(&slow).session(&material).0;
    let lines = compare(&vec![old], &vec![new]);
    let verify = lines.iter().find(|l| l.step == "verify").unwrap();
    assert!(verify.slower(20.0), "{}", table(&lines, 20.0));
}
