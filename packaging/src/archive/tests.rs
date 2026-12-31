use std::fs::File;
use std::io::Read;

use super::{Packed, pack};

fn files() -> Vec<Packed> {
    vec![Packed::program("run".to_owned(), b"program".to_vec()), Packed::file("read".to_owned(), vec![b'a'; 5000])]
}

#[test]
fn the_same_files_give_the_same_archive() {
    let folder = std::env::temp_dir().join(format!("zippy-pack-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    for ending in ["zip", "tar.gz"] {
        let (one, two) = (folder.join(format!("1.{ending}")), folder.join(format!("2.{ending}")));
        pack(&one, "f", &files()).unwrap();
        pack(&two, "f", &files()).unwrap();
        assert!(std::fs::read(&one).unwrap() == std::fs::read(&two).unwrap(), "{ending}");
    }

    let mut zip = zip::ZipArchive::new(File::open(folder.join("1.zip")).unwrap()).unwrap();
    let mut text = String::new();
    zip.by_name("f/run").unwrap().read_to_string(&mut text).unwrap();
    assert_eq!(text, "program");
    assert!(zip.by_name("f/read").unwrap().compressed_size() < 100);

    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(File::open(folder.join("1.tar.gz")).unwrap()));
    let entries = tar.entries().unwrap().map(|e| {
        let e = e.unwrap();
        (e.path().unwrap().display().to_string(), e.header().mode().unwrap(), e.header().mtime().unwrap())
    });
    assert_eq!(entries.collect::<Vec<_>>(), [("f/run".to_owned(), 0o755, 0), ("f/read".to_owned(), 0o644, 0)]);
    std::fs::remove_dir_all(&folder).unwrap();
}
