use super::*;

#[test]
fn a_url_loses_its_user_and_token() {
    let strip = without_credentials;
    assert_eq!(
        strip("batch request: https://ana:s3cret@lfs.example/x/y: 403"),
        "batch request: https://lfs.example/x/y: 403"
    );
    assert_eq!(
        strip("see https://lfs.example/a@b and ssh://git@host/r"),
        "see https://lfs.example/a@b and ssh://host/r"
    );
    assert_eq!(strip("no url here: a@b"), "no url here: a@b");
    // a signed URL: the token is in the query
    assert_eq!(
        strip("GET https://s3.example/o/ab?X-Amz-Signature=abc&X-Amz-Credential=k: 403 again"),
        "GET https://s3.example/o/ab?... 403 again"
    );
    assert_eq!(strip("https://u:p@h/p#frag"), "https://h/p?...");
}

fn git_lfs_says(reason: &str) -> Error {
    let oid = "7".repeat(64);
    smudge_error(
        &oid,
        &format!(
            "Downloading <unknown file> (5 B)\nError downloading object: <unknown file> (7777777): Smudge error: \
         Error downloading <unknown file> ({oid}): {reason}\n\nErrors logged to /r/.git/lfs/logs/1.log\n"
        ),
    )
}

#[test]
fn the_reason_is_shown_not_the_progress_line() {
    assert_eq!(
        git_lfs_says("batch response: no access").message,
        format!("git lfs smudge failed for {}: no access", "7".repeat(64))
    );
    assert!(smudge_error("ab", "Downloading x (5 B)\nfatal: broken\n").message.ends_with("ab: fatal: broken"));
    assert!(smudge_error("ab", "Downloading x (5 B)\n").message.ends_with("git-lfs gave no reason"));
    // `fetch_retrying` looks for both words, which git-lfs prints on two lines
    assert!(
        smudge_error("ab", "Permission denied\nerror processing config file\n")
            .message
            .ends_with("ab: Permission denied error processing config file")
    );
}

#[test]
fn a_missing_login_is_recognised() {
    let err = git_lfs_says("batch response: Git credentials for https://ana:s3cret@lfs.example/o/r not found.");
    assert_eq!(
        err.message,
        "git-lfs has no login for the LFS server (Git credentials for https://lfs.example/o/r not found)"
    );
    assert_eq!(err.kind, ErrorKind::NoLogin);
    assert_eq!(git_lfs_says("Authentication required: https://lfs.example/o/r").kind, ErrorKind::NoLogin);
    assert_eq!(git_lfs_says("dial tcp: lookup lfs.example: no such host").kind, ErrorKind::Other);
}

#[test]
fn a_pointer_is_read_like_git_lfs_reads_it() {
    let oid = "ab".repeat(32);
    let text = String::from_utf8(make_pointer(&oid, 5)).unwrap();
    assert_eq!(parse_pointer(text.as_bytes()), Some((oid.clone(), 5)));
    assert_eq!(parse_pointer(text.replace("5\n", "5\r\nx-more 1\r\n").as_bytes()), Some((oid.clone(), 5)));
    let huge = text.replace("size 5", "size 99999999999999999999999");
    assert_eq!(parse_pointer(huge.as_bytes()), Some((oid, u64::MAX)));
    for bad in [
        text.replace("size 5", "size -5"),
        text.replace("size 5", "size "),
        text.replace("sha256:ab", "sha256:AB"),
        text.replace("sha256:ab", "sha256:"),
        text.replace("spec/v1", "spec/v2"),
        format!("{text}{}", " ".repeat(MAX_POINTER_SIZE)),
    ] {
        assert_eq!(parse_pointer(bad.as_bytes()), None, "{bad}");
    }
}

#[test]
fn the_extension_of_a_part() {
    for (name, ext) in [("word/media/image1.PNG", "png"), ("a.b.jpg", "jpg"), ("mimetype", ""), ("end.", "")] {
        assert_eq!(ext_of(name), ext);
    }
}
