use std::{env, fs, process};

use super::archive::{Item, SIG_EOCD64, SIG_EOCD64_LOC, U16_MAX, U32_MAX, locate, read_entries, unpack};
use super::tree::split_matches_at;
use super::*;
use crate::compression::othermethods;
use crate::document::ziplayout::{SIG_CFH, SIG_EOCD, SIG_LFH};
use crate::num::{to_u64, to_usize};
use crate::util;
use std::collections::HashSet;

/// One field of a zip record.
fn put(out: &mut Vec<u8>, bytes: usize, value: u64) {
    out.extend(&value.to_le_bytes()[..bytes]);
}

/// A stored entry "a" with the content "data", then its directory line with
/// these sizes and this offset, and an extra field.
fn one_entry(size: u64, offset: u64, extra: &[u8]) -> (Vec<u8>, u64) {
    let mut z = Vec::new();
    for (n, value) in [(4, u64::from(SIG_LFH)), (2, 20), (2, 0), (2, 0), (4, 0), (4, 0), (4, 4), (4, 4), (2, 1), (2, 0)]
    {
        put(&mut z, n, value);
    }
    z.extend(b"adata");
    let start = to_u64(z.len());
    for (n, value) in [(4, u64::from(SIG_CFH)), (2, 20), (2, 20), (2, 0), (2, 0), (4, 0), (4, 0)] {
        put(&mut z, n, value);
    }
    for (n, value) in
        [(4, size), (4, size), (2, 1), (2, to_u64(extra.len())), (2, 0), (2, 0), (2, 0), (4, 0), (4, offset)]
    {
        put(&mut z, n, value);
    }
    z.push(b'a');
    z.extend(extra);
    (z, start)
}

fn end_record(z: &mut Vec<u8>, entries: u64, size: u64, start: u64) {
    for (n, value) in
        [(4, u64::from(SIG_EOCD)), (2, 0), (2, 0), (2, entries), (2, entries), (4, size), (4, start), (2, 0)]
    {
        put(z, n, value);
    }
}

fn read(z: &[u8]) -> Result<Vec<Item<'_>>> {
    let (start, size, _, base) = locate(z)?;
    read_entries(z, start, size, base)
}

/// The sizes and the offset of an entry in its zip64 extra field, and the
/// directory's place in a zip64 end record.
#[test]
fn zip64_records_are_read() {
    // another extra field first
    let mut extra = vec![9, 9, 2, 0, 0, 0, 1, 0, 24, 0];
    for value in [4, 4, 0] {
        put(&mut extra, 8, value);
    }
    let (mut z, start) = one_entry(U32_MAX, U32_MAX, &extra);
    let size = to_u64(z.len()) - start;
    let end64 = to_u64(z.len());
    for (n, value) in
        [(4, u64::from(SIG_EOCD64)), (8, 44), (2, 45), (2, 45), (4, 0), (4, 0), (8, 1), (8, 1), (8, size), (8, start)]
    {
        put(&mut z, n, value);
    }
    for (n, value) in [(4, u64::from(SIG_EOCD64_LOC)), (4, 0), (8, end64), (4, 1)] {
        put(&mut z, n, value);
    }
    end_record(&mut z, u64::from(U16_MAX), U32_MAX, U32_MAX);
    let items = read(&z).unwrap();
    assert_eq!((items.len(), items[0].comp), (1, &b"data"[..]));
    // a locator that points nowhere
    let at = z.len() - 22 - 12;
    z[at..at + 8].fill(0xFF);
    assert_eq!(read(&z).map_or(0, |i| i.len()), 0);
}

#[test]
fn a_damaged_directory_is_an_error() {
    let whole = |size, offset| {
        let (mut z, start) = one_entry(size, offset, b"");
        let len = to_u64(z.len()) - start;
        end_record(&mut z, 1, len, start);
        (z, to_usize(start))
    };
    let fails = |z: &[u8], why: &str| {
        let message = read(z).map(|_| ()).unwrap_err().0;
        assert!(message.contains(why), "{message:?} does not say {why:?}");
    };
    assert_eq!(read(&whole(4, 0).0).unwrap().len(), 1);
    fails(&whole(4, 5000).0, "past the end of the file");
    fails(&whole(4, 1).0, "Invalid LFH signature");
    let (mut z, start) = whole(4, 0);
    // a second directory line is announced: other bytes are there
    z.extend([0; 60]);
    let more = read_entries(&z, to_u64(start), 48, 0).map(|_| ()).unwrap_err().0;
    assert!(more.contains("Invalid CFH signature"), "{more}");
    z.truncate(start + 20);
    assert!(read_entries(&z, to_u64(start), 47, 0).map(|_| ()).unwrap_err().0.contains("cut short"));
    // the entry's own header says more than the file holds
    let (mut long, _) = whole(4, 0);
    long[18..22].copy_from_slice(&5000_u32.to_le_bytes());
    fails(&long, "runs past the end of the file");
}

#[test]
fn a_document_has_a_most_of_entries() {
    let mut z = Vec::new();
    let mut directory = Vec::new();
    for _ in 0..=util::MAX_ENTRIES {
        let (one, start) = one_entry(4, to_u64(z.len()), b"");
        z.extend(&one[..to_usize(start)]);
        directory.extend(&one[to_usize(start)..]);
    }
    let start = to_u64(z.len());
    z.extend(&directory);
    let err = read_entries(&z, start, to_u64(directory.len()), 0).map(|_| ()).unwrap_err();
    assert!(err.0.contains("more than 65534 entries"), "{err}");
}

/// bzip2 and LZMA are searched for their settings only up to a size; the
/// header's claim is enough to say no.
#[test]
fn a_very_large_bzip2_part_is_kept_as_it_is() {
    let (mut z, start) = one_entry(4, 0, b"");
    let size = to_u64(z.len()) - start;
    end_record(&mut z, 1, size, start);
    let mut items = read(&z).unwrap();
    items[0].method = othermethods::METHOD_BZIP2;
    items[0].usize_ = util::MAX_CODEC_SEARCH_BYTES + 1;
    unpack(&mut items);
    assert!(items[0].opaque.as_ref().unwrap().contains("too large to search"));
}

#[test]
fn a_name_is_a_part_or_a_folder() {
    let dir = env::temp_dir().join(format!("zippy-tree-{}", process::id()));
    let repo = Repository::init_bare(&dir).unwrap();
    let write = |names: &[&str], folders: &[&str]| {
        let files = names.iter().map(|n| (n.to_string(), Cow::Borrowed(&b"x"[..]))).collect();
        let dirs: Vec<String> = folders.iter().map(ToString::to_string).collect();
        write_tree(&repo, files, &dirs, &BTreeSet::new())
    };
    write(&["a/b", "a/c"], &["d"]).unwrap();
    for (names, dirs) in [(&["a", "a/b"][..], &[][..]), (&["a"], &["a"])] {
        assert!(write(names, dirs).unwrap_err().0.contains("a part and a folder share a name"));
    }
    fs::remove_dir_all(&dir).unwrap();
}

/// A tree clean did not write is not one to keep a pointer for.
#[test]
fn a_tree_too_deep_or_too_large_is_not_kept() {
    let dir = env::temp_dir().join(format!("zippy-kept-{}", process::id()));
    let repo = Repository::init_bare(&dir).unwrap();
    let mut deep = repo.treebuilder(None).unwrap();
    deep.insert("a.xml", repo.blob(b"text").unwrap(), 0o100_644).unwrap();
    let mut id = deep.write().unwrap();
    let kept = |root, left: &mut usize| {
        let tree = repo.find_tree(root).unwrap();
        split_matches_at(&repo, &tree, &BTreeSet::new(), "", 0, left, &mut HashSet::default()).unwrap()
    };
    assert!(kept(id, &mut 1) && !kept(id, &mut 0));
    for _ in 0..util::MAX_NAME_DEPTH + 5 {
        let mut builder = repo.treebuilder(None).unwrap();
        builder.insert("d", id, 0o040_000).unwrap();
        id = builder.write().unwrap();
    }
    assert!(!kept(id, &mut 1000));
    fs::remove_dir_all(&dir).unwrap();
}
