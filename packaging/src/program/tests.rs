use std::path::Path;

use super::{check_no_private_paths, newest_glibc, numbers};

#[test]
fn the_newest_glibc_is_found_by_number() {
    let symbols = "DF *UND* (GLIBC_2.4) a\nDF *UND* (GLIBC_2.28) b\n(GLIBC_2.3.4) c\n(GLIBC_PRIVATE) d\n";
    assert_eq!(newest_glibc(symbols), [2, 28]); // as text, 2.4 would be newer
    assert!(newest_glibc("GLIBC_2.34)") > numbers("2.28"));
    assert_eq!(newest_glibc("no marks"), [0; 0]);
}

#[test]
fn a_path_of_the_build_machine_is_refused() {
    let linux = Path::new("/home/someone");
    assert!(check_no_private_paths(b"\0/home/Someone/src/main.rs\0", linux).is_err());
    assert!(check_no_private_paths(b"\0zippy-git/src/main.rs\0", linux).is_ok());
    let windows = Path::new(r"C:\Users\someone");
    assert!(check_no_private_paths(br"c:\users\someone\x.c", windows).is_err());
    assert!(check_no_private_paths(b"C:/Users/someone/x.c", windows).is_err());
}
