mod utils;

use std::{
    io::{Cursor, Write},
    path::Path,
};

use fs_err as fs;
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

fn zip_bytes() -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    writer
        .start_file(
            "note.txt",
            SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
        )
        .unwrap();
    writer.write_all(b"synthetic archive contents").unwrap();
    writer.finish().unwrap().into_inner()
}

fn write_gzip(path: &Path, archive: &[u8]) {
    let file = fs::File::create(path).unwrap();
    let mut encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
    encoder.write_all(archive).unwrap();
    encoder.finish().unwrap();
}

fn assert_listing_prompt(dir: &Path, archive: &str, warning: &str) {
    let mut command = utils::cargo_bin();
    let assertion = command
        .current_dir(dir)
        .args(["list", archive, "--tree"])
        .write_stdin("y\n")
        .assert()
        .success();
    let output = assertion.get_output();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(warning), "{stderr}");
    assert!(stderr.contains("Do you want to list '"), "{stderr}");
    assert!(!stderr.contains("Do you want to decompress '"), "{stderr}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("note.txt"));
}

#[test]
fn list_with_unrecognized_extension_uses_list_prompt() {
    let (_tempdir, dir) = utils::testdir().unwrap();
    let archive = "package.sublime-package";
    fs::write(dir.join(archive), zip_bytes()).unwrap();

    assert_listing_prompt(dir, archive, "No recognized extensions in ");
}

#[test]
fn list_layered_zip_uses_list_prompt_and_zip_warning() {
    let (_tempdir, dir) = utils::testdir().unwrap();
    let archive = "archive.zip.gz";
    write_gzip(&dir.join(archive), &zip_bytes());

    assert_listing_prompt(dir, archive, "When chaining '.zip' with other formats");
}

#[test]
fn list_layered_sevenz_uses_list_prompt_and_sevenz_warning() {
    let (_tempdir, dir) = utils::testdir().unwrap();
    fs::write(dir.join("note.txt"), b"synthetic archive contents").unwrap();
    utils::cargo_bin()
        .current_dir(dir)
        .args(["compress", "note.txt", "archive.7z", "--yes"])
        .assert()
        .success();
    let archive = "archive.7z.gz";
    write_gzip(&dir.join(archive), &fs::read(dir.join("archive.7z")).unwrap());

    assert_listing_prompt(dir, archive, "When chaining '.7z' with other formats");
}
