use super::*;

/// One field of a zip record.
fn put(out: &mut Vec<u8>, bytes: usize, value: u64) {
    out.extend(&value.to_le_bytes()[..bytes]);
}

/// A stored entry "a" with the content "data", then its directory line with
/// these sizes and this offset, and an extra field.
fn one_entry(size: u64, offset: u64, extra: &[u8]) -> (Vec<u8>, u64) {
    let mut z = Vec::new();
    for (n, v) in [(4, SIG_LFH as u64), (2, 20), (2, 0), (2, 0), (4, 0), (4, 0), (4, 4), (4, 4), (2, 1), (2, 0)] {
        put(&mut z, n, v);
    }
    z.extend(b"adata");
    let start = z.len() as u64;
    for (n, v) in [(4, SIG_CFH as u64), (2, 20), (2, 20), (2, 0), (2, 0), (4, 0), (4, 0)] {
        put(&mut z, n, v);
    }
    for (n, v) in [(4, size), (4, size), (2, 1), (2, extra.len() as u64), (2, 0), (2, 0), (2, 0), (4, 0), (4, offset)] {
        put(&mut z, n, v);
    }
    z.push(b'a');
    z.extend(extra);
    (z, start)
}

fn end_record(z: &mut Vec<u8>, entries: u64, size: u64, start: u64) {
    for (n, v) in [(4, SIG_EOCD as u64), (2, 0), (2, 0), (2, entries), (2, entries), (4, size), (4, start), (2, 0)] {
        put(z, n, v);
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
    for v in [4, 4, 0] {
        put(&mut extra, 8, v);
    }
    let (mut z, start) = one_entry(U32_MAX, U32_MAX, &extra);
    let size = z.len() as u64 - start;
    let end64 = z.len() as u64;
    for (n, v) in
        [(4, SIG_EOCD64 as u64), (8, 44), (2, 45), (2, 45), (4, 0), (4, 0), (8, 1), (8, 1), (8, size), (8, start)]
    {
        put(&mut z, n, v);
    }
    for (n, v) in [(4, SIG_EOCD64_LOC as u64), (4, 0), (8, end64), (4, 1)] {
        put(&mut z, n, v);
    }
    end_record(&mut z, U16_MAX as u64, U32_MAX, U32_MAX);
    let items = read(&z).unwrap();
    assert_eq!((items.len(), items[0].comp), (1, &b"data"[..]));
    // a locator that points nowhere
    let at = z.len() - 22 - 12;
    z[at..at + 8].fill(0xFF);
    assert!(read(&z).map(|i| i.len()).unwrap_or(0) == 0);
}

#[test]
fn a_damaged_directory_is_an_error() {
    let whole = |size, offset| {
        let (mut z, start) = one_entry(size, offset, b"");
        let len = z.len() as u64 - start;
        end_record(&mut z, 1, len, start);
        (z, start as usize)
    };
    let fails = |z: &[u8], why: &str| {
        let e = read(z).map(|_| ()).unwrap_err().0;
        assert!(e.contains(why), "{e:?} does not say {why:?}");
    };
    assert_eq!(read(&whole(4, 0).0).unwrap().len(), 1);
    fails(&whole(4, 5000).0, "past the end of the file");
    fails(&whole(4, 1).0, "Invalid LFH signature");
    let (mut z, start) = whole(4, 0);
    // a second directory line is announced: other bytes are there
    z.extend([0; 60]);
    let more = read_entries(&z, start as u64, 48, 0).map(|_| ()).unwrap_err().0;
    assert!(more.contains("Invalid CFH signature"), "{more}");
    z.truncate(start + 20);
    assert!(read_entries(&z, start as u64, 47, 0).map(|_| ()).unwrap_err().0.contains("cut short"));
    // the entry's own header says more than the file holds
    let (mut z, _) = whole(4, 0);
    z[18..22].copy_from_slice(&5000u32.to_le_bytes());
    fails(&z, "runs past the end of the file");
}

#[test]
fn a_document_has_a_most_of_entries() {
    let mut z = Vec::new();
    let mut directory = Vec::new();
    for _ in 0..=crate::util::MAX_ENTRIES {
        let (one, start) = one_entry(4, z.len() as u64, b"");
        z.extend(&one[..start as usize]);
        directory.extend(&one[start as usize..]);
    }
    let start = z.len() as u64;
    z.extend(&directory);
    let e = read_entries(&z, start, directory.len() as u64, 0).map(|_| ()).unwrap_err();
    assert!(e.0.contains("more than 65534 entries"), "{e}");
}

/// bzip2 and LZMA are searched for their settings only up to a size; the
/// header's claim is enough to say no.
#[test]
fn a_very_large_bzip2_part_is_kept_as_it_is() {
    let (mut z, start) = one_entry(4, 0, b"");
    let size = z.len() as u64 - start;
    end_record(&mut z, 1, size, start);
    let mut items = read(&z).unwrap();
    items[0].method = othermethods::METHOD_BZIP2;
    items[0].usize_ = crate::util::MAX_CODEC_SEARCH_BYTES + 1;
    unpack(&mut items);
    assert!(items[0].opaque.as_ref().unwrap().contains("too large to search"));
}

#[test]
fn a_name_is_a_part_or_a_folder() {
    let dir = std::env::temp_dir().join(format!("zippy-tree-{}", std::process::id()));
    let repo = Repository::init_bare(&dir).unwrap();
    let write = |names: &[&str], dirs: &[&str]| {
        let files = names.iter().map(|n| (n.to_string(), Cow::Borrowed(&b"x"[..]))).collect();
        let dirs: Vec<String> = dirs.iter().map(|d| d.to_string()).collect();
        write_tree(&repo, files, &dirs, &BTreeSet::new())
    };
    assert!(write(&["a/b", "a/c"], &["d"]).is_ok());
    for (names, dirs) in [(&["a", "a/b"][..], &[][..]), (&["a"], &["a"])] {
        assert!(write(names, dirs).unwrap_err().0.contains("a part and a folder share a name"));
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A tree clean did not write is not one to keep a pointer for.
#[test]
fn a_tree_too_deep_or_too_large_is_not_kept() {
    let dir = std::env::temp_dir().join(format!("zippy-kept-{}", std::process::id()));
    let repo = Repository::init_bare(&dir).unwrap();
    let mut deep = repo.treebuilder(None).unwrap();
    deep.insert("a.xml", repo.blob(b"text").unwrap(), 0o100644).unwrap();
    let mut id = deep.write().unwrap();
    let kept = |id, left: &mut usize| {
        let tree = repo.find_tree(id).unwrap();
        split_matches_at(&repo, &tree, &BTreeSet::new(), "", 0, left, &mut Default::default()).unwrap()
    };
    assert!(kept(id, &mut 1) && !kept(id, &mut 0));
    for _ in 0..crate::util::MAX_NAME_DEPTH + 5 {
        let mut b = repo.treebuilder(None).unwrap();
        b.insert("d", id, 0o040000).unwrap();
        id = b.write().unwrap();
    }
    assert!(!kept(id, &mut 1000));
    std::fs::remove_dir_all(&dir).unwrap();
}
