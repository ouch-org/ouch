mod utils;

use fs_err as fs;

// `--password` is only used to decompress or list, so compressing must say it is ignored
#[test]
fn compress_warns_that_password_does_not_encrypt() {
    let (_tempdir, dir) = crate::utils::testdir().unwrap();

    fs::write(dir.join("in.txt"), "hello").unwrap();

    let output = crate::utils::cargo_bin()
        .current_dir(dir)
        .args(["compress", "--password", "secret", "in.txt", "out.zip"])
        .output()
        .unwrap();

    assert!(output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--password has no effect when compressing"), "{stderr}");

    assert!(dir.join("out.zip").exists());
}
