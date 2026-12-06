mod utils;

use fs_err as fs;

// a truncated stream must fail and not leave a partial output file behind
#[test]
fn truncated_gzip_leaves_no_partial_file() {
    let (_tempdir, dir) = crate::utils::testdir().unwrap();

    let content: Vec<u8> = (0..200_000u32).flat_map(|n| n.to_le_bytes()).collect();
    fs::write(dir.join("f.bin"), &content).unwrap();
    crate::utils::cargo_bin()
        .current_dir(dir)
        .args(["compress", "f.bin", "f.bin.gz"])
        .assert()
        .success();
    fs::remove_file(dir.join("f.bin")).unwrap();

    let compressed = fs::read(dir.join("f.bin.gz")).unwrap();
    fs::write(dir.join("t.bin.gz"), &compressed[..compressed.len() / 2]).unwrap();

    crate::utils::cargo_bin()
        .current_dir(dir)
        .args(["decompress", "--yes", "t.bin.gz"])
        .assert()
        .failure()
        .code(1);

    assert!(!dir.join("t").join("t.bin").exists());
}
