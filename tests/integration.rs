#[macro_use]
mod utils;

use std::{
    io::Write,
    iter::once,
    path::{Path, PathBuf},
};

use anyhow::Result;
use bstr::ByteSlice;
use fs_err as fs;
use itertools::Itertools;
use memchr::memmem;
use parse_display::Display;
use pretty_assertions::assert_eq;
use proptest::sample::size_range;
use rand::{RngExt, rngs::SmallRng};
use strum::IntoEnumIterator as _;
use test_strategy::{Arbitrary, proptest};

use crate::utils::{assert_same_directory, testdir, write_random_content};

#[derive(Arbitrary, Clone, Copy, Debug, Display)]
#[display(style = "lowercase")]
enum DirectoryExtension {
    #[display("7z")]
    SevenZ,
    Tar,
    Tbz,
    Tbz2,
    #[cfg(feature = "bzip3")]
    Tbz3,
    Tgz,
    Tlz,
    Tlz4,
    Tlzma,
    Tsz,
    Txz,
    Tzst,
    Zip,
}

#[derive(Arbitrary, Clone, Copy, Debug, Display, strum::EnumIter)]
#[display(style = "lowercase")]
enum MainDirectoryExtension {
    #[display("7z")]
    SevenZ,
    Tar,
    Zip,
}

/// Extensions of single file compression formats
#[derive(Arbitrary, Debug, Display)]
#[display(style = "lowercase")]
enum FileExtension {
    Bz2,
    #[cfg(feature = "bzip3")]
    Bz3,
    Gz,
    Lz,
    Lz4,
    Lzma,
    Sz,
    Xz,
    Zst,
    Br,
}

#[derive(Arbitrary, Debug, Display)]
#[display("{0}")]
enum Extension {
    Directory(DirectoryExtension),
    File(FileExtension),
}

/// Converts a list of extension structs to string
fn merge_extensions(ext: impl ToString, exts: &[FileExtension]) -> String {
    once(ext.to_string())
        .chain(exts.iter().map(|x| x.to_string()))
        .collect::<Vec<_>>()
        .join(".")
}

/// Create random nested directories and files under the specified directory
fn create_random_files(dir: impl Into<PathBuf>, depth: u8, rng: &mut SmallRng) {
    if depth == 0 {
        return;
    }

    let dir = &dir.into();

    // create 0 to 4 random files
    for _ in 0..rng.random_range(0..=4u32) {
        write_random_content(
            &mut tempfile::Builder::new().tempfile_in(dir).unwrap().keep().unwrap().0,
            rng,
        );
    }

    // create more random files in 0 to 2 new directories
    for _ in 0..rng.random_range(0..=2u32) {
        create_random_files(tempfile::tempdir_in(dir).unwrap().path(), depth - 1, rng);
    }
}

/// Create n random files on directory dir
fn create_n_random_files(n: usize, dir: impl Into<PathBuf>, rng: &mut SmallRng) {
    let dir: &PathBuf = &dir.into();

    for _ in 0..n {
        write_random_content(
            &mut tempfile::Builder::new()
                .prefix("file")
                .tempfile_in(dir)
                .unwrap()
                .keep()
                .unwrap()
                .0,
            rng,
        );
    }
}

/// Compress and decompress a single empty file
#[proptest(cases = 200)]
fn single_empty_file(ext: Extension, #[any(size_range(0..8).lift())] exts: Vec<FileExtension>) {
    let (_tempdir, dir) = testdir().unwrap();
    let before = &dir.join("before");
    fs::create_dir(before).unwrap();
    let before_file = &before.join("file");
    let archive = &dir.join(format!("file.{}", merge_extensions(ext, &exts)));
    let after = &dir.join("after");
    fs::write(before_file, []).unwrap();
    ouch!("-A", "c", before_file, archive);
    ouch!("-A", "d", archive, "-d", after);
    assert_same_directory(before, after, false);
}

/// Compress and decompress a single file
#[proptest(cases = 150)]
fn single_file(
    ext: Extension,
    #[any(size_range(0..6).lift())] exts: Vec<FileExtension>,
    // Use faster --level for slower CI targets
    #[cfg_attr(not(any(target_arch = "arm", target_abi = "eabihf")), strategy(proptest::option::of(0i16..12)))]
    #[cfg_attr(target_arch = "arm", strategy(proptest::option::of(0i16..6)))]
    level: Option<i16>,
) {
    let (_tempdir, dir) = testdir().unwrap();
    let before = &dir.join("before");
    fs::create_dir(before).unwrap();
    let before_file = &before.join("file");
    let archive = &dir.join(format!("file.{}", merge_extensions(ext, &exts)));
    let after = &dir.join("after");
    write_random_content(
        &mut fs::File::create(before_file).unwrap(),
        &mut rand::make_rng::<SmallRng>(),
    );
    if let Some(level) = level {
        ouch!("-A", "c", "-l", level.to_string(), before_file, archive);
    } else {
        ouch!("-A", "c", before_file, archive);
    }
    ouch!("-A", "d", archive, "-d", after);
    assert_same_directory(before, after, false);
}

/// A negative `--level` must clamp to the minimum compression, not the maximum.
///
/// Regression test: the level was cast to an unsigned integer before clamping, so
/// `-1i16 as u32` became 4294967295 and `clamp(0, 9)` returned 9, silently giving
/// maximum compression instead of minimum.
#[test]
fn negative_compression_level_is_not_maximum() {
    let (_tempdir, dir) = testdir().unwrap();
    let before_file = &dir.join("file");
    // Highly compressible content, so the compression level actually changes the output size
    fs::write(before_file, "ouch".repeat(64 * 1024)).unwrap();

    let compress_with_level = |level: &str, name: &str| {
        let archive = &dir.join(name);
        ouch!("-A", "c", format!("--level={level}"), before_file, archive);
        fs::metadata(archive).unwrap().len()
    };

    let negative = compress_with_level("-1", "negative.gz");
    let maximum = compress_with_level("9", "maximum.gz");

    assert_ne!(
        negative, maximum,
        "--level=-1 must not produce the same output as --level=9 (maximum compression)"
    );
}

/// Compress and decompress a single file over stdin.
#[proptest(cases = 200)]
fn single_file_stdin(
    ext: Extension,
    #[any(size_range(0..8).lift())] exts: Vec<FileExtension>,
    // Use faster --level for slower CI targets
    #[cfg_attr(not(any(target_arch = "arm", target_abi = "eabihf")), strategy(proptest::option::of(0i16..12)))]
    #[cfg_attr(target_arch = "arm", strategy(proptest::option::of(0i16..6)))]
    level: Option<i16>,
) {
    let (_tempdir, dir) = testdir().unwrap();
    let before = &dir.join("before");
    fs::create_dir(before).unwrap();
    let before_file = &before.join("file");
    let format = merge_extensions(&ext, &exts);
    let archive = &dir.join(format!("file.{format}"));
    let after = &dir.join("after");
    write_random_content(
        &mut fs::File::create(before_file).unwrap(),
        &mut rand::make_rng::<SmallRng>(),
    );
    if let Some(level) = level {
        ouch!("-A", "c", "-l", level.to_string(), before_file, archive);
    } else {
        ouch!("-A", "c", before_file, archive);
    }
    crate::utils::cargo_bin()
        .args(["-A", "-y", "d", "-", "-d", after.to_str().unwrap(), "--format", &format])
        .pipe_stdin(archive)
        .unwrap()
        .assert()
        .success();

    match ext {
        Extension::Directory(_) => {}
        // Ouch writes to `ouch-output` when the input is stdin
        // Change the top-level "before" directory to match
        Extension::File(_) => fs::rename(before_file, before_file.with_file_name("ouch-output")).unwrap(),
    };

    assert_same_directory(before, after, false);
}

/// Compress and decompress a directory with random content generated with `create_random_files`
#[proptest(cases = 25)]
fn multiple_files(
    ext: DirectoryExtension,
    #[any(size_range(0..1).lift())] extra_extensions: Vec<FileExtension>,
    #[strategy(0u8..3)] depth: u8,
) {
    let (_tempdir, dir) = testdir().unwrap();
    let before = &dir.join("before");
    let before_dir = &before.join("dir");
    fs::create_dir_all(before_dir).unwrap();
    let archive = &dir.join(format!("archive.{}", merge_extensions(ext, &extra_extensions)));
    let after = &dir.join("after");
    create_random_files(before_dir, depth, &mut rand::make_rng::<SmallRng>());
    ouch!("-A", "c", before_dir, archive);
    ouch!("-A", "d", archive, "-d", after);
    assert_same_directory(before, after, !matches!(ext, DirectoryExtension::Zip));
}

#[proptest(cases = 25)]
fn multiple_files_with_conflict_and_choice_to_merge(
    ext: DirectoryExtension,
    #[any(size_range(0..1).lift())] extra_extensions: Vec<FileExtension>,
    #[strategy(0u8..3)] depth: u8,
) {
    let (_tempdir, dir) = testdir().unwrap();

    let before = &dir.join("before");
    let before_dir = &before.join("dir");
    fs::create_dir_all(before_dir).unwrap();
    create_random_files(before_dir, depth, &mut rand::make_rng::<SmallRng>());

    let after = &dir.join("after");
    fs::create_dir_all(after).unwrap();
    let unrelated_file = after.join("unrelated.txt");
    fs::write(&unrelated_file, "keep this").unwrap();

    let archive = &dir.join(format!("archive.{}", merge_extensions(ext, &extra_extensions)));
    ouch!("-A", "c", before_dir, archive);

    crate::utils::cargo_bin()
        .arg("decompress")
        .arg(archive)
        .arg("-d")
        .arg(after)
        .write_stdin("m")
        .assert()
        .success();

    assert_eq!("keep this", fs::read_to_string(&unrelated_file).unwrap());
    fs::remove_file(unrelated_file).unwrap();
    assert_same_directory(before, after, false);
}

#[proptest(cases = 25)]
fn multiple_files_with_conflict_and_choice_to_not_overwrite(
    ext: DirectoryExtension,
    #[any(size_range(0..1).lift())] extra_extensions: Vec<FileExtension>,
    #[strategy(0u8..3)] depth: u8,
) {
    let (_tempdir, dir) = testdir().unwrap();

    let before = &dir.join("before");
    let before_dir = &before.join("dir");
    fs::create_dir_all(before_dir).unwrap();
    create_random_files(before_dir, depth, &mut rand::make_rng::<SmallRng>());

    let after = &dir.join("after");
    let after_dir = &after.join("dir");
    fs::create_dir_all(after_dir).unwrap();

    let after_backup = &dir.join("after_backup");
    let after_backup_dir = &after_backup.join("dir");
    fs::create_dir_all(after_backup_dir).unwrap();

    // Create a file with the same name as one of the files in the after directory
    fs::write(after_dir.join("something.txt"), "Some content").unwrap();
    fs::copy(after_dir.join("something.txt"), after_backup_dir.join("something.txt")).unwrap();

    let archive = &dir.join(format!("archive.{}", merge_extensions(ext, &extra_extensions)));
    ouch!("-A", "c", before_dir, archive);

    crate::utils::cargo_bin()
        .arg("decompress")
        .arg(archive)
        .arg("-d")
        .arg(after)
        .arg("--no")
        .assert()
        .success();

    assert_same_directory(after, after_backup, false);
}

#[proptest(cases = 25)]
fn multiple_files_with_conflict_and_choice_to_rename(
    ext: DirectoryExtension,
    #[any(size_range(0..1).lift())] extra_extensions: Vec<FileExtension>,
) {
    let (_tempdir, root_path) = testdir().unwrap();

    let src_files_path = root_path.join("src_files");
    fs::create_dir_all(&src_files_path).unwrap();
    create_n_random_files(5, &src_files_path, &mut rand::make_rng::<SmallRng>());

    // Make destiny already filled to force a conflict
    let dest_files_path = root_path.join("dest_files");
    fs::create_dir_all(&dest_files_path).unwrap();
    create_n_random_files(5, &dest_files_path, &mut rand::make_rng::<SmallRng>());

    let archive = &root_path.join(format!("archive.{}", merge_extensions(ext, &extra_extensions)));
    ouch!("-A", "c", &src_files_path, archive);

    let dest_files_path_renamed = &root_path.join("dest_files_1");
    assert_eq!(false, dest_files_path_renamed.exists());

    crate::utils::cargo_bin()
        .arg("decompress")
        .arg(archive)
        .arg("-d")
        .arg(&dest_files_path)
        .write_stdin("r")
        .assert()
        .success();

    assert_same_directory(src_files_path, dest_files_path_renamed.join("src_files"), false);
}

#[proptest(cases = 25)]
fn multiple_files_with_conflict_and_choice_to_rename_with_already_a_renamed(
    ext: DirectoryExtension,
    #[any(size_range(0..1).lift())] extra_extensions: Vec<FileExtension>,
) {
    let (_tempdir, root_path) = testdir().unwrap();

    let src_files_path = root_path.join("src_files");
    fs::create_dir_all(&src_files_path).unwrap();
    create_n_random_files(5, &src_files_path, &mut rand::make_rng::<SmallRng>());

    // Make destiny already filled and destiny with '_1'
    let dest_files_path = root_path.join("dest_files");
    fs::create_dir_all(&dest_files_path).unwrap();
    create_n_random_files(5, &dest_files_path, &mut rand::make_rng::<SmallRng>());

    let dest_files_path_1 = root_path.join("dest_files_1");
    fs::create_dir_all(&dest_files_path_1).unwrap();
    create_n_random_files(5, &dest_files_path_1, &mut rand::make_rng::<SmallRng>());

    let archive = &root_path.join(format!("archive.{}", merge_extensions(ext, &extra_extensions)));
    ouch!("-A", "c", &src_files_path, archive);

    let dest_files_path_renamed = &root_path.join("dest_files_2");
    assert_eq!(false, dest_files_path_renamed.exists());

    crate::utils::cargo_bin()
        .arg("decompress")
        .arg(archive)
        .arg("-d")
        .arg(&dest_files_path)
        .write_stdin("r")
        .assert()
        .success();

    assert_same_directory(src_files_path, dest_files_path_renamed.join("src_files"), false);
}

/// Zip entries compressed with Deflate64 and BZip2 by 7-Zip.
#[test]
fn unpack_zip_deflate64_and_bzip2() {
    let (_tempdir, dir) = testdir().unwrap();
    let archive = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("tests/data/deflate64_bzip2.zip");
    ouch!("d", archive, "-d", dir);

    let expected = "Testing 123\n".repeat(200);
    for name in ["deflate64.txt", "bzip2.txt"] {
        assert_eq!(expected, fs::read_to_string(dir.join(name)).unwrap(), "{name}");
    }
}

#[cfg(feature = "unrar")]
#[test]
fn unpack_rar() -> Result<(), Box<dyn std::error::Error>> {
    fn test_unpack_rar_single(input: &Path) -> Result<(), Box<dyn std::error::Error>> {
        let (_tempdir, dirpath) = testdir()?;
        let unpacked_path = &dirpath.join("testfile.txt");
        ouch!("-A", "d", input, "-d", dirpath);
        let content = fs::read_to_string(unpacked_path)?;
        assert_eq!(content, "Testing 123\n");

        Ok(())
    }

    let mut datadir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR")?);
    datadir.push("tests/data");
    ["testfile.rar3.rar.gz", "testfile.rar5.rar"]
        .iter()
        .try_for_each(|path| test_unpack_rar_single(&datadir.join(path)))?;

    Ok(())
}

/// A wrong password for encrypted names must fail and --remove keeps the archive
#[cfg(feature = "unrar")]
#[test]
fn unpack_rar_with_encrypted_names() {
    let (_tempdir, dir) = testdir().unwrap();
    let data = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("tests/data/encrypted_names.rar");
    let archive = dir.join("archive.rar");
    fs::copy(data, &archive).unwrap();

    let decompress = |password: &str| {
        crate::utils::cargo_bin()
            .current_dir(dir)
            .args(["decompress", "archive.rar", "--remove", "--password", password])
            .assert()
    };
    decompress("wrong").failure();
    assert!(archive.exists());
    decompress("secret").success();
    assert!(!archive.exists());
    assert_eq!(
        "Testing 123\n",
        fs::read_to_string(dir.join("archive/testfile.txt")).unwrap()
    );
}

/// A damaged header can hide files so it must fail and --remove keeps the archive
#[cfg(feature = "unrar")]
#[test]
fn unpack_rar_with_damaged_header_fails_and_keeps_archive() {
    let (_tempdir, dir) = testdir().unwrap();
    let data = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("tests/data/testfile.rar5.rar");
    let mut bytes = fs::read(data).unwrap();
    let name = bytes.find(b"testfile.txt").unwrap();
    bytes[name] ^= 1;
    let archive = dir.join("archive.rar");
    fs::write(&archive, bytes).unwrap();

    crate::utils::cargo_bin()
        .current_dir(dir)
        .args(["decompress", "archive.rar", "--remove"])
        .assert()
        .failure();
    assert!(archive.exists());
}

/// A split rar is unpacked from its first volume and keeps the good files when a later volume is bad
#[cfg(feature = "unrar")]
#[test]
fn split_rar_archive() {
    let (_tempdir, dir) = testdir().unwrap();
    let data = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("tests/data");
    let add_volume = |name: &str| fs::copy(data.join(name), dir.join(name)).unwrap();
    let ouch = |command: &str| {
        crate::utils::cargo_bin()
            .current_dir(dir)
            .args([command, "split.part1.rar", "--yes"])
            .assert()
    };

    add_volume("split.part1.rar");
    fs::write(dir.join("split.part2.rar"), "").unwrap();
    let list = ouch("list").failure();
    assert!(list.get_output().stdout.find(b"first.txt").is_some());
    ouch("decompress").failure();
    assert!(dir.join("split.part1/first.txt").is_file());

    add_volume("split.part2.rar");
    ouch("list").failure();
    ouch("decompress").failure();

    add_volume("split.part3.rar");
    let list = ouch("list").success();
    assert!(list.get_output().stdout.find(b"split.txt").is_some());
    ouch("decompress").success();
    let content = fs::read_to_string(dir.join("split.part1/split.txt")).unwrap();
    assert_eq!("split content\n".repeat(140), content);
}

/// Unpacking a rar stops at the size limit
#[cfg(feature = "unrar")]
#[test]
fn unpack_rar_respects_the_size_limit() {
    let (_tempdir, dir) = testdir().unwrap();
    let archive = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("tests/data/testfile.rar5.rar");
    let decompress = |limit: &str| {
        crate::utils::cargo_bin()
            .env("OUCH_MAX_DECOMPRESSED_BYTES", limit)
            .arg("decompress")
            .arg(&archive)
            .arg("-d")
            .arg(dir)
            .assert()
    };
    decompress("11").failure();
    decompress("12").success();
}

#[cfg(feature = "unrar")]
#[test]
fn unpack_rar_stdin() -> Result<(), Box<dyn std::error::Error>> {
    fn test_unpack_rar_single(input: &Path, format: &str) -> Result<(), Box<dyn std::error::Error>> {
        let (_tempdir, dirpath) = testdir()?;
        let unpacked_path = &dirpath.join("testfile.txt");
        crate::utils::cargo_bin()
            .args([
                "-A",
                "-y",
                "d",
                "-",
                "-d",
                dirpath.to_str().unwrap(),
                "--format",
                format,
            ])
            .pipe_stdin(input)
            .unwrap()
            .assert()
            .success();
        let content = fs::read_to_string(unpacked_path)?;
        assert_eq!(content, "Testing 123\n");

        Ok(())
    }

    let mut datadir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR")?);
    datadir.push("tests/data");
    [("testfile.rar3.rar.gz", "rar.gz"), ("testfile.rar5.rar", "rar")]
        .iter()
        .try_for_each(|(path, format)| test_unpack_rar_single(&datadir.join(path), format))?;

    Ok(())
}

#[cfg(unix)]
#[test]
fn symlink_pack_and_unpack() -> Result<()> {
    for ext in MainDirectoryExtension::iter() {
        eprintln!("ext = {ext}");

        let (_tempdir, root_path) = testdir()?;

        let src_files_path = root_path.join("src_files");
        let folder_path = src_files_path.join("folder");
        fs::create_dir_all(&folder_path)?;

        let mut files_path = ["file1.txt", "file2.txt", "file3.txt", "file4.txt", "file5.txt"]
            .into_iter()
            .map(|f| src_files_path.join(f))
            .inspect(|path| {
                let mut file = fs::File::create(path).unwrap();
                file.write_all("Some content".as_bytes()).unwrap();
            })
            .collect::<Vec<_>>();

        let dest_files_path = root_path.join("dest_files");
        fs::create_dir_all(&dest_files_path)?;

        let symlink_path = src_files_path.join(Path::new("symlink"));
        let symlink_folder_path = src_files_path.join(Path::new("symlink_folder"));
        std::os::unix::fs::symlink(&files_path[0], &symlink_path)?;
        std::os::unix::fs::symlink(&folder_path, &symlink_folder_path)?;

        files_path.push(symlink_path);

        let archive = &root_path.join(format!("archive.{ext}"));

        crate::utils::cargo_bin()
            .arg("compress")
            .args(files_path.clone())
            .arg(archive)
            .assert()
            .success();

        crate::utils::cargo_bin()
            .arg("decompress")
            .arg(archive)
            .arg("-d")
            .arg(&dest_files_path)
            .assert()
            .success();

        // check the symlink stand still
        for f in dest_files_path.as_path().read_dir()? {
            let f = f?;
            if f.file_name() == "symlink" || f.file_name() == "symlink_folder" {
                assert!(f.file_type()?.is_symlink())
            }
        }

        fs::remove_file(archive)?;
        fs::remove_dir_all(&dest_files_path)?;

        // follow-symlinks is rejected under the sandbox so keep it off here.
        crate::utils::cargo_bin()
            .env("OUCH_NO_SANDBOX", "1")
            .arg("compress")
            .arg("--follow-symlinks")
            .args(files_path)
            .arg(archive)
            .assert()
            .success();

        crate::utils::cargo_bin()
            .arg("decompress")
            .arg(archive)
            .arg("-d")
            .arg(&dest_files_path)
            .assert()
            .success();

        // check there is no symlinks
        for f in dest_files_path.as_path().read_dir()? {
            let f = f?;
            assert!(!f.file_type().unwrap().is_symlink())
        }
    }
    Ok(())
}

/// Passing a symlink to a non-empty directory directly as an input argument must store
/// only the symlink itself (not its children) unless `--follow-symlinks` is set.
#[cfg(unix)]
#[test]
fn directory_symlink_input_not_followed_without_flag() -> Result<()> {
    for ext in MainDirectoryExtension::iter() {
        eprintln!("ext = {ext}");

        let (_tempdir, dir) = testdir()?;
        let real_dir = dir.join("real_dir");
        fs::create_dir_all(real_dir.join("sub"))?;
        fs::write(real_dir.join("a.txt"), "hello")?;
        fs::write(real_dir.join("sub/b.txt"), "world")?;

        let dir_link = dir.join("dir_link");
        std::os::unix::fs::symlink("real_dir", &dir_link)?;

        let archive = dir.join(format!("archive.{ext}"));
        crate::utils::cargo_bin()
            .arg("compress")
            .arg(&dir_link)
            .arg(&archive)
            .assert()
            .success();

        // Only the symlink entry itself should be stored, not its target's children.
        let listed = crate::utils::cargo_bin()
            .arg("list")
            .arg("--quiet")
            .arg(&archive)
            .assert()
            .success();
        let stdout = String::from_utf8(listed.get_output().stdout.clone())?;
        let entries: Vec<&str> = stdout.lines().collect();
        assert_eq!(
            entries,
            vec!["dir_link"],
            "unexpected archive entries for {ext}: {entries:?}"
        );

        let output = dir.join("output");
        crate::utils::cargo_bin()
            .arg("decompress")
            .arg(&archive)
            .arg("--dir")
            .arg(&output)
            .assert()
            .success();

        let extracted = output.join("dir_link");
        assert!(
            extracted.is_symlink(),
            "extracted entry should remain a symlink for {ext}"
        );
        assert_eq!(fs::read_link(&extracted)?, Path::new("real_dir"));

        // With --follow-symlinks, the linked directory and its contents should be archived.
        let archive_followed = dir.join(format!("archive_followed.{ext}"));
        crate::utils::cargo_bin()
            .env("OUCH_NO_SANDBOX", "1")
            .arg("compress")
            .arg("--follow-symlinks")
            .arg(&dir_link)
            .arg(&archive_followed)
            .assert()
            .success();

        let output_followed = dir.join("output_followed");
        crate::utils::cargo_bin()
            .arg("decompress")
            .arg(&archive_followed)
            .arg("--dir")
            .arg(&output_followed)
            .assert()
            .success();

        let extracted_followed = output_followed.join("dir_link");
        assert!(!extracted_followed.is_symlink());
        assert!(extracted_followed.is_dir());
        assert_eq!(fs::read_to_string(extracted_followed.join("a.txt"))?, "hello");
        assert_eq!(fs::read_to_string(extracted_followed.join("sub/b.txt"))?, "world");

        // A broken symlink passed directly with --follow-symlinks must still fail.
        let broken_link = dir.join("broken_link");
        std::os::unix::fs::symlink("does_not_exist", &broken_link)?;
        let archive_broken = dir.join(format!("archive_broken.{ext}"));
        crate::utils::cargo_bin()
            .env("OUCH_NO_SANDBOX", "1")
            .arg("compress")
            .arg("--follow-symlinks")
            .arg(&broken_link)
            .arg(&archive_broken)
            .assert()
            .failure();
    }
    Ok(())
}

/// Test that broken symlinks are stored without reading their target.
#[cfg(unix)]
#[test]
fn broken_symlink_stored_successfully() -> Result<()> {
    for ext in MainDirectoryExtension::iter() {
        eprintln!("ext = {ext}");

        let (_tempdir, dir) = testdir().unwrap();

        // Create a broken symlink (points to non-existent target)
        let broken_symlink = dir.join("broken_link");
        let broken_target = "/nonexistent/path";
        fs::os::unix::fs::symlink(broken_target, &broken_symlink).unwrap();
        let archive = dir.join(format!("archive.{ext}"));
        let output = dir.join("output");

        assert!(broken_symlink.is_symlink());

        crate::utils::cargo_bin()
            .arg("compress")
            .arg(broken_symlink)
            .arg(&archive)
            .assert()
            .success();

        crate::utils::cargo_bin()
            .arg("decompress")
            .arg(&archive)
            .arg("--dir")
            .arg(&output)
            .assert()
            .success();

        let target = fs::read_link(output.join("broken_link")).unwrap();
        assert_eq!(Path::new(&target), broken_target);
    }
    Ok(())
}

/// Different files that would replace each other are refused before an old archive is replaced.
#[test]
fn compress_refuses_files_with_same_name() {
    for format in ["tar", "zip", "7z"] {
        let (_tempdir, dir) = testdir().unwrap();
        for parent in ["a", "b"] {
            fs::create_dir_all(dir.join(parent).join("x")).unwrap();
            fs::write(dir.join(parent).join("x").join(parent), parent).unwrap();
            fs::write(dir.join(parent).join("x/same"), "same").unwrap();
            #[cfg(unix)]
            std::os::unix::fs::symlink("same", dir.join(parent).join("x/link")).unwrap();
        }
        fs::write(dir.join("a/x/hard"), "hard").unwrap();
        fs::hard_link(dir.join("a/x/hard"), dir.join("b/x/hard")).unwrap();
        let archive = dir.join(format!("archive.{format}"));
        let compress = || {
            crate::utils::cargo_bin()
                .args(["--yes", "compress"])
                .args(["a/x", "b/x", "a/x"].map(|input| dir.join(input)))
                .arg(&archive)
                .assert()
        };

        // Folders and equal files are merged and an input given twice is packed once
        compress().success();
        let output = dir.join("output");
        // This fails when an equal file is stored twice and causes a question
        crate::utils::cargo_bin()
            .arg("decompress")
            .args([&archive, Path::new("--dir"), &output])
            .assert()
            .success();
        for name in ["a", "b", "same", "hard"] {
            assert_eq!(
                name,
                fs::read_to_string(output.join("x").join(name)).unwrap(),
                "{format}"
            );
        }

        fs::write(dir.join("b/x/a"), "other").unwrap();
        fs::write(&archive, "old").unwrap();
        compress().failure();
        assert_eq!("old", fs::read_to_string(&archive).unwrap(), "{format}");
    }
}

/// An old archive is kept when an input cannot be read.
#[cfg(unix)]
#[test]
fn compress_keeps_old_archive_when_input_is_locked() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let (_tempdir, dir) = testdir().unwrap();
    let locked = dir.join("locked");
    fs::create_dir(dir.join("d")).unwrap();
    symlink("missing", dir.join("broken")).unwrap();
    symlink("locked", dir.join("link")).unwrap();
    symlink("../locked", dir.join("d/link")).unwrap();
    fs::write(&locked, "data").unwrap();
    fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    // Root can read every file
    let is_root = fs::File::open(&locked).is_ok();

    for (input, archive, option) in [
        ("broken", "a.gz", "--quiet"),
        ("broken", "a.tar", "--follow-symlinks"),
        ("locked", "a.tar", "--quiet"),
        ("link", "a.gz", "--quiet"),
        ("d", "a.zip", "--follow-symlinks"),
    ] {
        if is_root && input != "broken" {
            continue;
        }
        let archive = dir.join(archive);
        fs::write(&archive, "old").unwrap();
        crate::utils::cargo_bin()
            .args(["compress", "--yes", option])
            .args([&dir.join(input), &archive])
            .assert()
            .failure();
        assert_eq!("old", fs::read_to_string(&archive).unwrap(), "{input} {option}");
    }
    // A tar stores the link without its target
    ouch!("c", dir.join("link"), dir.join("link.tar"));
}

#[cfg(unix)]
#[test]
fn special_files_are_skipped_when_compressing() {
    use std::{
        ffi::CString,
        os::unix::{ffi::OsStrExt, net::UnixListener},
    };

    for ext in MainDirectoryExtension::iter() {
        eprintln!("ext = {ext}");

        let (_tempdir, dir) = testdir().unwrap();
        let input = dir.join("input");
        let output = dir.join("output");

        fs::create_dir_all(&input).unwrap();
        fs::create_dir_all(&output).unwrap();

        fs::write(input.join("file.txt"), "Some content").unwrap();

        // No archive format can store a socket or a fifo, and opening a fifo blocks forever
        let _socket = UnixListener::bind(input.join("socket")).unwrap();
        let fifo = CString::new(input.join("fifo").as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o644) }, 0);

        let archive = dir.join(format!("archive.{ext}"));

        crate::utils::cargo_bin()
            .arg("compress")
            .arg(&input)
            .arg(&archive)
            .assert()
            .success();

        crate::utils::cargo_bin()
            .arg("decompress")
            .arg(&archive)
            .arg("-d")
            .arg(&output)
            .assert()
            .success();

        let mut unpacked = fs::read_dir(output.join("input"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        unpacked.sort();

        assert_eq!(unpacked, ["file.txt"]);
    }
}

#[cfg(unix)]
#[test]
fn broken_symlink_error_when_compressing_with_follow_symlinks() {
    for ext in MainDirectoryExtension::iter() {
        eprintln!("ext = {ext}");

        let (_tempdir, dir) = testdir().unwrap();
        let input = dir.join("input");
        let output = dir.join("output");

        fs::create_dir_all(&input).unwrap();
        fs::create_dir_all(&output).unwrap();

        // Create a broken symlink
        let broken_symlink = input.join("broken_link");
        fs::os::unix::fs::symlink("/nonexistent/path", &broken_symlink).unwrap();

        let archive = dir.join(format!("archive.{ext}"));

        // follow-symlinks is rejected under the sandbox so keep it off here.
        crate::utils::cargo_bin()
            .env("OUCH_NO_SANDBOX", "1")
            .arg("compress")
            .arg("--follow-symlinks")
            .arg(&input)
            .arg(&archive)
            .assert()
            .failure();
    }
}

#[cfg(unix)]
#[test]
fn symlink_treatment_inside_nested_dirs_with_follow_symlinks_flag() {
    for (ext, follow_symlinks_flag) in MainDirectoryExtension::iter().cartesian_product([false, true]) {
        eprintln!("ext = {ext}");

        let (_tempdir, dir) = testdir().unwrap();
        let input_a = dir.join("input_a");
        let input_b = dir.join("input_b");

        fs::create_dir_all(&input_a).unwrap();
        fs::create_dir_all(&input_b).unwrap();

        let input1_nested_dir = dir.join("input_a/dir1/dir2");
        fs::create_dir_all(&input1_nested_dir).unwrap();
        // create a symlink called dir3
        // points to directory at the second input folder
        fs::os::unix::fs::symlink(input_b.join("target_here"), dir.join("input_a/dir1/dir2/dir3")).unwrap();

        let input_b_nested_dir = dir.join("input_b/target_here/dir4/dir5");
        let input_b_file = dir.join("input_b/target_here/dir4/dir5/file");
        fs::create_dir_all(&input_b_nested_dir).unwrap();
        fs::write(input_b_file, "contents").unwrap();

        let archive = dir.join(format!("archive.{ext}"));

        let mut cmd = crate::utils::cargo_bin();
        // follow-symlinks is rejected under the sandbox so keep it off here.
        cmd.env("OUCH_NO_SANDBOX", "1");
        cmd.arg("compress");
        if follow_symlinks_flag {
            cmd.arg("--follow-symlinks");
        }
        cmd.arg(&input_a).arg(&archive).assert().success();

        let output = dir.join("output");
        crate::utils::cargo_bin()
            .arg("decompress")
            .arg(archive)
            .arg("--dir")
            .arg(&output)
            .assert()
            .success();

        assert_eq!(
            "contents",
            fs::read_to_string(output.join("input_a/dir1/dir2/dir3/dir4/dir5/file")).unwrap(),
        );
        assert_eq!(
            !follow_symlinks_flag,
            output.join("input_a/dir1/dir2/dir3").is_symlink(),
        );
    }
}

#[test]
fn no_git_folder_after_decompression_with_gitignore_flag_active() {
    use std::process::Command;

    let (_tempdir, dir_path) = testdir().unwrap();

    let before = dir_path.join("before");

    let decompressed = dir_path.join("decompressed");

    // Create directory and a dummy file
    fs::create_dir(&before).unwrap();
    fs::write(before.join("hello.txt"), b"Hello, world!").unwrap();

    // Run `git init` inside it
    Command::new("git")
        .arg("init")
        .current_dir(&before)
        .output()
        .expect("failed to run git init");

    assert!(before.join(".git").exists(), ".git folder should exist after git init");

    // Compress it
    let archive = dir_path.join("archive.zip");
    ouch!("c", &before, &archive, "--gitignore");

    // Decompress it
    ouch!("d", &archive, "-d", &decompressed);

    // Find the subdirectory inside decompressed (e.g., "before")
    let decompressed_subdir = fs::read_dir(&decompressed)
        .unwrap()
        .find_map(Result::ok)
        .map(|entry| entry.path())
        .expect("Expected one directory inside decompressed");

    // Assert that the decompressed folder does not include `.git/`
    assert!(
        !decompressed_subdir.join(".git").exists(),
        ".git folder should not exist after decompression"
    );
}

#[proptest(cases = 25)]
fn enable_gitignore_flag_should_work_without_git(
    ext: DirectoryExtension,
    #[any(size_range(0..1).lift())] extra_extensions: Vec<FileExtension>,
) {
    let (_tempdir, root_path) = testdir()?;
    let source_path = root_path.join(format!("in_{}", merge_extensions(ext, &extra_extensions)));
    fs::create_dir_all(&source_path)?;
    let out_path = root_path.join(format!("out_{}", merge_extensions(ext, &extra_extensions)));
    fs::create_dir_all(&out_path)?;

    let mut gitignore_file = fs::File::create(source_path.join(".gitignore"))?;
    gitignore_file.write_all(b"a")?;
    let mut ignore_file = fs::File::create(source_path.join(".ignore"))?;
    ignore_file.write_all(b"b")?;

    fs::File::create(source_path.join("a"))?;
    fs::File::create(source_path.join("b"))?;
    fs::File::create(source_path.join("c"))?;

    let archive = root_path.join(format!("archive.{}", merge_extensions(ext, &extra_extensions)));
    crate::utils::cargo_bin()
        .arg("compress")
        .arg("--gitignore")
        .arg("--hidden")
        .arg(&source_path)
        .arg(&archive)
        .assert()
        .success();

    crate::utils::cargo_bin()
        .arg("decompress")
        .arg(archive)
        .arg("-d")
        .arg(&out_path)
        .assert()
        .success();

    // only the file name 'c' exists
    assert_eq!(
        1,
        out_path
            .join(format!("in_{}", merge_extensions(ext, &extra_extensions)))
            .as_path()
            .read_dir()?
            .count()
    );
}

#[proptest(cases = 25)]
fn unpack_multiple_sources_into_the_same_destination_with_merge(
    ext: DirectoryExtension,
    #[any(size_range(0..1).lift())] extra_extensions: Vec<FileExtension>,
) {
    let (_tempdir, root_path) = testdir()?;
    let source_path = root_path
        .join(format!("example_{}", merge_extensions(ext, &extra_extensions)))
        .join("sub_a")
        .join("sub_b")
        .join("sub_c");

    fs::create_dir_all(&source_path)?;
    let archive = root_path.join(format!("archive.{}", merge_extensions(ext, &extra_extensions)));
    crate::utils::cargo_bin()
        .arg("compress")
        .args([
            fs::File::create(source_path.join("file1.txt"))?.path(),
            fs::File::create(source_path.join("file2.txt"))?.path(),
            fs::File::create(source_path.join("file3.txt"))?.path(),
        ])
        .arg(&archive)
        .assert()
        .success();

    fs::remove_dir_all(&source_path)?;
    fs::create_dir_all(&source_path)?;
    let archive1 = root_path.join(format!("archive1.{}", merge_extensions(ext, &extra_extensions)));
    crate::utils::cargo_bin()
        .arg("compress")
        .args([
            fs::File::create(source_path.join("file3.txt"))?.path(),
            fs::File::create(source_path.join("file4.txt"))?.path(),
            fs::File::create(source_path.join("file5.txt"))?.path(),
        ])
        .arg(&archive1)
        .assert()
        .success();

    let out_path = root_path.join(format!("out_{}", merge_extensions(ext, &extra_extensions)));
    fs::create_dir_all(&out_path)?;

    crate::utils::cargo_bin()
        .arg("decompress")
        .arg(archive)
        .arg("-d")
        .arg(&out_path)
        .assert()
        .success();

    crate::utils::cargo_bin()
        .arg("decompress")
        .arg(archive1)
        .arg("-d")
        .arg(&out_path)
        .write_stdin("m\no\n")
        .assert()
        .success();

    assert_eq!(5, out_path.as_path().read_dir()?.count());
}

#[test]
fn reading_nested_archives_with_two_archive_extensions_adjacent() {
    let archive_formats = MainDirectoryExtension::iter();

    for (first_archive, second_archive) in archive_formats.clone().cartesian_product(archive_formats.rev()) {
        let (_tempdir, dir) = testdir().unwrap();
        let in_dir = |path: &str| format!("{}/{}", dir.display(), path);

        fs::write(in_dir("a.txt"), "contents").unwrap();

        let files = [
            "a.txt",
            &format!("b.{first_archive}"),
            &format!("c.{first_archive}.{second_archive}"),
        ];
        let transformations = [first_archive, second_archive];
        let compressed_path = in_dir(files.last().unwrap());

        for (window, format) in files.windows(2).zip(transformations.iter()) {
            let [a, b] = [window[0], window[1]].map(in_dir);
            crate::utils::cargo_bin()
                .args(["compress", &a, &b, "--format", &format.to_string()])
                .assert()
                .success();
        }

        let output = crate::utils::cargo_bin()
            .args(["list", &compressed_path, "--yes"])
            .assert()
            .failure()
            .get_output()
            .clone();
        let stderr = output.stderr.to_str().unwrap();
        assert!(memmem::find(stderr.as_bytes(), b"use `--format` to specify what format to use").is_some());

        let output = crate::utils::cargo_bin()
            .args(["decompress", &compressed_path, "--dir", &in_dir("out"), "--yes"])
            .assert()
            .failure()
            .get_output()
            .clone();
        let stderr = output.stderr.to_str().unwrap();
        assert!(memmem::find(stderr.as_bytes(), b"use `--format` to specify what format to use").is_some());
    }
}

#[test]
fn reading_nested_archives_with_two_archive_extensions_interleaved() {
    let archive_formats = MainDirectoryExtension::iter();

    for (first_archive, second_archive) in archive_formats.clone().cartesian_product(archive_formats.rev()) {
        let (_tempdir, dir) = testdir().unwrap();
        let in_dir = |path: &str| format!("{}/{}", dir.display(), path);

        fs::write(in_dir("a.txt"), "contents").unwrap();

        let files = [
            "a.txt",
            &format!("c.{first_archive}"),
            &format!("d.{first_archive}.zst"),
            &format!("e.{first_archive}.zst.{second_archive}"),
            &format!("f.{first_archive}.zst.{second_archive}.lz4"),
        ];
        let transformations = [&first_archive.to_string(), "zst", &second_archive.to_string(), "lz4"];
        let compressed_path = in_dir(files.last().unwrap());

        for (window, format) in files.windows(2).zip(transformations.iter()) {
            let [a, b] = [window[0], window[1]].map(in_dir);
            crate::utils::cargo_bin()
                .args(["compress", &a, &b, "--format", format])
                .assert()
                .success();
        }

        let output = crate::utils::cargo_bin()
            .args(["list", &compressed_path, "--yes"])
            .assert()
            .failure()
            .get_output()
            .clone();
        let stderr = output.stderr.to_str().unwrap();
        assert!(memmem::find(stderr.as_bytes(), b"use `--format` to specify what format to use").is_some());

        let output = crate::utils::cargo_bin()
            .args(["decompress", &compressed_path, "--dir", &in_dir("out"), "--yes"])
            .assert()
            .failure()
            .get_output()
            .clone();
        let stderr = output.stderr.to_str().unwrap();
        assert!(memmem::find(stderr.as_bytes(), b"use `--format` to specify what format to use").is_some());
    }
}

#[test]
fn compressing_archive_with_two_archive_formats() {
    let archive_formats = MainDirectoryExtension::iter();

    for (first_archive, second_archive) in archive_formats.clone().cartesian_product(archive_formats.rev()) {
        let (_tempdir, dir_path) = testdir().unwrap();
        let dir = dir_path.display().to_string();

        let output = crate::utils::cargo_bin()
            .args([
                "compress",
                "README.md",
                &format!("{dir}/out.{first_archive}.{second_archive}"),
                "--yes",
            ])
            .assert()
            .failure()
            .get_output()
            .clone();

        let stderr = output.stderr.to_str().unwrap();
        assert!(memmem::find(stderr.as_bytes(), b"use `--format` to specify what format to use").is_some());

        let output = crate::utils::cargo_bin()
            .args([
                "compress",
                "README.md",
                &format!("{dir}/out.{first_archive}.{second_archive}"),
                "--yes",
                "--format",
                &format!("{first_archive}.{second_archive}"),
            ])
            .assert()
            .failure()
            .get_output()
            .clone();

        let stderr = output.stderr.to_str().unwrap();
        assert!(
            memmem::find(
                stderr.as_bytes(),
                b"can only be used at the start of the file extension",
            )
            .is_some()
        );

        crate::utils::cargo_bin()
            .args([
                "compress",
                "README.md",
                &format!("{dir}/out.{first_archive}.{second_archive}"),
                "--yes",
                "--format",
                &first_archive.to_string(),
            ])
            .assert()
            .success();
    }
}

#[test]
fn fail_when_compressing_archive_as_the_second_extension() {
    for archive_format in MainDirectoryExtension::iter() {
        let (_tempdir, dir_path) = testdir().unwrap();
        let dir = dir_path.display().to_string();

        let output = crate::utils::cargo_bin()
            .args([
                "compress",
                "README.md",
                &format!("{dir}/out.zst.{archive_format}"),
                "--yes",
            ])
            .assert()
            .failure()
            .get_output()
            .clone();

        let stderr = output.stderr.to_str().unwrap();
        assert!(memmem::find(stderr.as_bytes(), b"use `--format` to specify what format to use").is_some());

        let output = crate::utils::cargo_bin()
            .args([
                "compress",
                "README.md",
                &format!("{dir}/out_file"),
                "--yes",
                "--format",
                &format!("zst.{archive_format}"),
            ])
            .assert()
            .failure()
            .get_output()
            .clone();

        let stderr = output.stderr.to_str().unwrap();
        assert!(
            memmem::find(
                stderr.as_bytes(),
                format!("'{archive_format}' can only be used at the start of the file extension").as_bytes(),
            )
            .is_some()
        );
    }
}

#[test]
fn sevenz_list_should_not_failed() {
    let (_tempdir, root_path) = testdir().unwrap();
    let src_files_path = root_path.join("src_files");
    fs::create_dir_all(&src_files_path).unwrap();

    let archive = root_path.join("archive.7z.gz");
    crate::utils::cargo_bin()
        .arg("compress")
        .arg("--yes")
        .arg(fs::File::create(src_files_path.join("README.md")).unwrap().path())
        .arg(&archive)
        .assert()
        .success();

    let res = crate::utils::cargo_bin()
        .arg("list")
        .arg("--yes")
        .arg(&archive)
        .assert()
        .success();

    assert!(res.get_output().stdout.find(b"README.md").is_some());
    assert!(res.get_output().stderr.find(b"The format '.7z'").is_some());
}

fn create_listing_archive(dir: &Path, archive: &str) {
    let file = dir.join("note.txt");
    fs::write(&file, b"synthetic archive contents").unwrap();
    crate::utils::cargo_bin()
        .args(["compress", "--yes"])
        .arg(&file)
        .arg(dir.join(archive))
        .assert()
        .success();
}

fn assert_listing_prompt(dir: &Path, archive: &str, warning: &str) {
    let assertion = crate::utils::cargo_bin()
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
    assert!(output.stdout.find(b"note.txt").is_some());
}

#[test]
fn list_with_unrecognized_extension_uses_list_prompt() {
    let (_tempdir, dir) = testdir().unwrap();
    create_listing_archive(dir, "archive.zip");
    let archive = "package.sublime-package";
    fs::rename(dir.join("archive.zip"), dir.join(archive)).unwrap();
    assert_listing_prompt(dir, archive, "No recognized extensions in ");
}

#[test]
fn list_layered_zip_uses_list_prompt_and_zip_warning() {
    let (_tempdir, dir) = testdir().unwrap();
    let archive = "archive.zip.gz";
    create_listing_archive(dir, archive);
    assert_listing_prompt(dir, archive, "When chaining '.zip' with other formats");
}

#[test]
fn list_layered_sevenz_uses_list_prompt_and_sevenz_warning() {
    let (_tempdir, dir) = testdir().unwrap();
    let archive = "archive.7z.gz";
    create_listing_archive(dir, archive);
    assert_listing_prompt(dir, archive, "When chaining '.7z' with other formats");
}

#[test]
fn list_show_size_displays_uncompressed_sizes() {
    let (_tempdir, root_path) = testdir().unwrap();
    let src_files_path = root_path.join("src_files");
    fs::create_dir_all(&src_files_path).unwrap();

    let file_path = src_files_path.join("hello.txt");
    fs::write(&file_path, "hello world").unwrap(); // 11 bytes

    let archive = root_path.join("archive.tar");
    crate::utils::cargo_bin()
        .arg("compress")
        .arg("--yes")
        .arg(&file_path)
        .arg(&archive)
        .assert()
        .success();

    // With `--show-size`, the pretty-printed size is shown alongside the entry.
    let with_flag = crate::utils::cargo_bin()
        .args(["list", "--show-size"])
        .arg(&archive)
        .assert()
        .success();
    let stdout = with_flag.get_output().stdout.clone();
    assert!(stdout.find(b"hello.txt").is_some());
    assert!(stdout.find(b"11.00").is_some());

    // Without the flag, the default output is unchanged and carries no size.
    let without_flag = crate::utils::cargo_bin().arg("list").arg(&archive).assert().success();
    let stdout = without_flag.get_output().stdout.clone();
    assert!(stdout.find(b"hello.txt").is_some());
    assert!(stdout.find(b"11.00").is_none());
}

#[test]
fn list_depth_limits_shown_entries() {
    let (_tempdir, root_path) = testdir().unwrap();
    let src = root_path.join("listdir");
    fs::create_dir_all(src.join("sub")).unwrap();
    fs::write(src.join("top.txt"), "contents").unwrap();
    fs::write(src.join("sub").join("deep.txt"), "contents").unwrap();

    let archive = root_path.join("archive.tar.gz");
    crate::utils::cargo_bin()
        .args(["compress", src.to_str().unwrap(), archive.to_str().unwrap(), "--yes"])
        .assert()
        .success();

    // Without a limit the nested file shows up.
    let full = crate::utils::cargo_bin()
        .args(["list", archive.to_str().unwrap(), "--yes"])
        .assert()
        .success();
    assert!(full.get_output().stdout.find(b"deep.txt").is_some());

    // `--depth 1` only keeps the top-level directory.
    for extra in [&[][..], &["--tree"]] {
        let limited = crate::utils::cargo_bin()
            .args(["list", archive.to_str().unwrap(), "--depth", "1", "--yes"])
            .args(extra)
            .assert()
            .success();
        let stdout = limited.get_output().stdout.clone();
        assert!(stdout.find(b"listdir").is_some());
        assert!(stdout.find(b"top.txt").is_none());
        assert!(stdout.find(b"deep.txt").is_none());
    }
}

#[test]
fn list_depth_ignores_leading_current_dir() {
    let (_tempdir, root_path) = testdir().unwrap();
    let archive = root_path.join("dot.tar");
    let mut builder = tar::Builder::new(fs::File::create(&archive).unwrap());
    for (name, data) in [
        ("./", ""),
        ("root.txt", "contents"),
        ("./top.txt", "contents"),
        ("./sub/", ""),
        ("./sub/deep.txt", "contents"),
    ] {
        let mut header = tar::Header::new_gnu();
        header.as_gnu_mut().unwrap().name[..name.len()].copy_from_slice(name.as_bytes());
        let entry_type = if name.ends_with('/') {
            tar::EntryType::Directory
        } else {
            tar::EntryType::Regular
        };
        header.set_entry_type(entry_type);
        header.set_size(data.len() as u64);
        header.set_cksum();
        builder.append(&header, data.as_bytes()).unwrap();
    }
    builder.finish().unwrap();

    for extra in [&[][..], &["--tree"]] {
        let root = crate::utils::cargo_bin()
            .args(["list", archive.to_str().unwrap(), "--depth", "0", "--yes"])
            .args(extra)
            .assert()
            .success();
        let stdout = &root.get_output().stdout;
        assert!(stdout.find(b"./").is_some(), "{extra:?}");
        assert!(stdout.find(b"root.txt").is_none(), "{extra:?}");
        assert!(stdout.find(b"top.txt").is_none(), "{extra:?}");

        let limited = crate::utils::cargo_bin()
            .args(["list", archive.to_str().unwrap(), "--depth", "1", "--yes"])
            .args(extra)
            .assert()
            .success();
        let stdout = limited.get_output().stdout.clone();
        assert!(stdout.find(b"top.txt").is_some(), "{extra:?}");
        assert!(stdout.find(b"sub").is_some(), "{extra:?}");
        assert!(stdout.find(b"deep.txt").is_none(), "{extra:?}");
    }
}

// TODO: for supporting windows hard link easier
// we should wait for this issue
// https://github.com/rust-lang/rust/issues/63010
#[cfg(unix)]
#[test]
fn tar_hardlink_pack_and_unpack() {
    use std::{fs::hard_link, os::unix::fs::MetadataExt};

    let (_tempdir, root_path) = testdir().unwrap();
    let source_path = root_path.join("hardlink");
    fs::create_dir_all(&source_path).unwrap();
    let out_path = root_path.join("out");
    fs::create_dir_all(&out_path).unwrap();

    let source = fs::File::create(source_path.join("source")).unwrap();
    let link1 = source_path.join("link1");
    let link2 = source_path.join("link2");
    hard_link(source.path(), link1.as_path()).unwrap();
    hard_link(source.path(), link2.as_path()).unwrap();

    let archive = root_path.join("archive.tar.gz");
    crate::utils::cargo_bin()
        .arg("compress")
        .arg(&source_path)
        .arg(&archive)
        .assert()
        .success();

    crate::utils::cargo_bin()
        .arg("decompress")
        .arg(archive)
        .arg("-d")
        .arg(&out_path)
        .assert()
        .success();

    let out_source_meta = fs::File::open(out_path.join("hardlink").join("source"))
        .unwrap()
        .metadata()
        .unwrap();
    let out_link1_meta = fs::File::open(out_path.join("hardlink").join("link1"))
        .unwrap()
        .metadata()
        .unwrap();
    let out_link2_meta = fs::File::open(out_path.join("hardlink").join("link2"))
        .unwrap()
        .metadata()
        .unwrap();

    assert!(out_source_meta.nlink() > 1);
    assert!(out_link1_meta.nlink() > 1);
    assert!(out_link2_meta.nlink() > 1);

    assert_eq!(out_source_meta.dev(), out_link1_meta.dev());
    assert_eq!(out_link1_meta.dev(), out_link2_meta.dev());

    assert_eq!(out_source_meta.ino(), out_link1_meta.ino());
    assert_eq!(out_link1_meta.ino(), out_link2_meta.ino());
}

#[test]
fn compress_with_rename_conflict() {
    let (_tempdir, root_path) = testdir().unwrap();

    let file_path = root_path.join("file.txt");
    fs::write(&file_path, "content").unwrap();

    let archive = root_path.join("archive.tar.gz");

    for _ in 0..3 {
        crate::utils::cargo_bin()
            .arg("compress")
            .arg(&file_path)
            .arg(&archive)
            .write_stdin("r\n")
            .assert()
            .success();
    }

    assert!(root_path.join("archive.tar.gz").exists());
    assert!(root_path.join("archive_1.tar.gz").exists());
    assert!(root_path.join("archive_2.tar.gz").exists());
}

// --password encrypts zip and 7z archives and is refused for formats that cannot be encrypted
#[test]
fn compress_with_password_encrypts_or_fails() {
    let (_tempdir, dir) = testdir().unwrap();
    fs::write(dir.join("in.txt"), "secret").unwrap();

    for archive in ["out.zip", "out.7z"] {
        crate::utils::cargo_bin()
            .args(["compress", "in.txt", archive, "--password", "pw"])
            .current_dir(dir)
            .assert()
            .success();
        crate::utils::cargo_bin()
            .args(["decompress", archive, "-d", &format!("{archive}-plain")])
            .current_dir(dir)
            .assert()
            .failure();
        crate::utils::cargo_bin()
            .args([
                "decompress",
                archive,
                "-d",
                &format!("{archive}-out"),
                "--password",
                "pw",
            ])
            .current_dir(dir)
            .assert()
            .success();
        let out = dir.join(format!("{archive}-out"));
        assert_eq!("secret", fs::read_to_string(out.join("in.txt")).unwrap());
    }

    crate::utils::cargo_bin()
        .args(["compress", "in.txt", "out.tar.gz", "--password", "pw"])
        .current_dir(dir)
        .assert()
        .failure();
    assert!(!dir.join("out.tar.gz").exists());

    // The environment variable only serves decompress and list
    crate::utils::cargo_bin()
        .args(["compress", "in.txt", "out.tar.gz"])
        .env("OUCH_PASSWORD", "pw")
        .current_dir(dir)
        .assert()
        .success();

    // An empty password protects nothing
    crate::utils::cargo_bin()
        .args(["compress", "in.txt", "empty.zip", "--password", ""])
        .current_dir(dir)
        .assert()
        .failure();
    assert!(!dir.join("empty.zip").exists());

    // The compress variable encrypts like --password
    crate::utils::cargo_bin()
        .args(["compress", "in.txt", "env.zip"])
        .env("OUCH_COMPRESS_PASSWORD", "pw")
        .current_dir(dir)
        .assert()
        .success();
    crate::utils::cargo_bin()
        .args(["decompress", "env.zip", "-d", "env-plain"])
        .current_dir(dir)
        .assert()
        .failure();
}

/// Zip does not encrypt names and sizes, so listing them needs no password
#[test]
fn list_encrypted_zip_without_password() {
    let (_tempdir, dir) = testdir().unwrap();
    fs::create_dir(dir.join("docs")).unwrap();
    fs::write(dir.join("docs").join("in.txt"), "secret").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("in.txt", dir.join("docs").join("link")).unwrap();

    crate::utils::cargo_bin()
        .args(["compress", "docs", "out.zip", "--password", "pw"])
        .current_dir(dir)
        .assert()
        .success();

    let list = |password: &[&str]| {
        let output = crate::utils::cargo_bin()
            .args(["list", "out.zip", "--show-size"])
            .args(password)
            .current_dir(dir)
            .assert()
            .success();
        String::from_utf8(output.get_output().stdout.clone()).unwrap()
    };

    let without_password = list(&[]);
    assert!(
        without_password
            .lines()
            .any(|line| line.contains("6.00   B") && line.ends_with("in.txt")),
        "{without_password}"
    );

    // The target of a symlink is encrypted
    if cfg!(unix) {
        assert!(
            without_password.lines().any(|line| line.ends_with("docs/link")),
            "{without_password}"
        );
        let with_password = list(&["--password", "pw"]);
        assert!(with_password.contains("docs/link -> in.txt"), "{with_password}");
    }
}

/// Compressing onto an existing directory name must fail and leave that
/// directory and its contents intact, never delete it.
#[test]
fn compress_onto_existing_directory_is_refused_and_keeps_it() {
    let (_tempdir, dir) = testdir().unwrap();
    fs::write(dir.join("file.txt"), "data").unwrap();

    let target = dir.join("backup.zip");
    fs::create_dir(&target).unwrap();
    fs::create_dir(target.join("photos")).unwrap();
    fs::write(target.join("photos").join("1.jpg"), "irreplaceable").unwrap();

    crate::utils::cargo_bin()
        .args(["compress", "file.txt", "backup.zip", "--yes"])
        .current_dir(dir)
        .assert()
        .failure();

    assert!(target.is_dir(), "the directory target must remain a directory");
    assert_eq!(
        "irreplaceable",
        fs::read_to_string(target.join("photos").join("1.jpg")).unwrap(),
        "the directory contents must be intact"
    );
}

#[test]
fn decompress_with_mismatched_extension_should_use_detected_format() {
    let (_tempdir, test_dir) = testdir().unwrap();

    let original_file = test_dir.join("input.txt");
    fs::write(&original_file, "Hello, world!").unwrap();

    let gzip_archive = test_dir.join("archive.gz");
    let misnamed_archive = test_dir.join("archive.zst");

    crate::utils::cargo_bin()
        .arg("compress")
        .arg(&original_file)
        .arg(&gzip_archive)
        .assert()
        .success();

    // Rename the .gz file to have a .zst extension (wrong extension)
    fs::rename(&gzip_archive, &misnamed_archive).unwrap();

    let output_dir = test_dir.join("output");
    fs::create_dir(&output_dir).unwrap();

    let output = crate::utils::cargo_bin()
        .arg("decompress")
        .arg(misnamed_archive)
        .arg("--dir")
        .arg(output_dir)
        .assert()
        .failure()
        .get_output()
        .clone();

    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("Format mismatch"), "Expected format mismatch error");
    assert!(stderr.contains("--format"), "Expected hint about --format flag");
}

#[proptest(cases = 10)]
fn decompress_with_unknown_extension_should_detect_format_and_ask(
    ext: FileExtension,
    contains_extension_in_filename: bool,
) {
    let (_tempdir, test_dir) = testdir()?;

    // Brotli has no magic bytes
    if let FileExtension::Br = ext {
        return Ok(());
    }

    let original_file = test_dir.join("input.txt");
    let original_content = "Hello, world!";
    fs::write(&original_file, original_content)?;

    let compressed_archive = test_dir.join(format!("file.{ext}"));

    crate::utils::cargo_bin()
        .arg("compress")
        .arg(&original_file)
        .arg(&compressed_archive)
        .assert()
        .success();

    let erased_ext_filename = if contains_extension_in_filename {
        "file.unknown"
    } else {
        "file"
    };
    let unknown_path = test_dir.join(erased_ext_filename);
    // Rename to have an unknown extension (no recognized format)
    fs::rename(&compressed_archive, &unknown_path)?;

    let output_dir = test_dir.join("output");
    fs::create_dir(&output_dir)?;

    crate::utils::cargo_bin()
        .arg("decompress")
        .arg(&unknown_path)
        .arg("--dir")
        .arg(&output_dir)
        .write_stdin("y\n")
        .assert()
        .success();

    // Ouch adds this suffix so it doesn't conflict with other stuff
    let decompressed_file = output_dir.join("file-output");
    let decompressed_content = fs::read_to_string(&decompressed_file)?;
    assert_eq!(decompressed_content, original_content);
}

/// Helper function to test decompression of concatenated streams (issue #855).
/// Takes a file extension and a compression function that compresses a single chunk.
fn test_concatenated_streams(extension: &str, compress_chunk: impl Fn(&[u8]) -> Vec<u8>) {
    let (_tempdir, root_path) = testdir().unwrap();

    // Create content for three separate streams
    let chunks: &[&[u8]] = &[
        b"First stream content - this is stream 1\n",
        b"Second stream content - this is stream 2\n",
        b"Third stream content - this is stream 3\n",
    ];

    // Create the concatenated file
    let concatenated_path = root_path.join(format!("concatenated.{extension}"));
    {
        let mut file = fs::File::create(&concatenated_path).unwrap();
        for chunk in chunks {
            file.write_all(&compress_chunk(chunk)).unwrap();
        }
    }

    // Decompress using ouch
    crate::utils::cargo_bin()
        .arg("decompress")
        .arg(&concatenated_path)
        .arg("-d")
        .arg(root_path)
        .arg("--yes")
        .assert()
        .success();

    // Verify the output contains all streams
    let output_path = root_path.join("concatenated");
    let output_content = fs::read(&output_path).unwrap();
    let expected_content: Vec<u8> = chunks.iter().flat_map(|c| c.iter().copied()).collect();
    assert_eq!(
        output_content, expected_content,
        "Decompressed content should contain all concatenated {extension} streams"
    );
}

/// Directory conflicts during decompression must not offer the destructive overwrite action.
/// An invalid overwrite choice should be ignored, allowing the user to choose merge instead.
#[test]
fn decompress_directory_conflict_preserves_unrelated_contents() {
    let (_tempdir, dir) = testdir().unwrap();
    let input_folder = dir.join("folder");
    let archive = dir.join("archive.zip");
    let output_dir = dir.join("out");

    fs::create_dir(&input_folder).unwrap();
    fs::write(input_folder.join("file"), "archive content").unwrap();
    crate::utils::cargo_bin()
        .arg("compress")
        .arg(&input_folder)
        .arg(&archive)
        .assert()
        .success();

    fs::create_dir(&output_dir).unwrap();
    fs::write(output_dir.join("important.txt"), "keep this").unwrap();

    crate::utils::cargo_bin()
        .arg("decompress")
        .arg(&archive)
        .arg("--dir")
        .arg(&output_dir)
        .write_stdin("o\nm\n")
        .assert()
        .success();

    assert_eq!(
        "keep this",
        fs::read_to_string(output_dir.join("important.txt")).unwrap(),
        "choosing overwrite removed unrelated destination contents"
    );
    assert_eq!(
        "archive content",
        fs::read_to_string(output_dir.join("folder").join("file")).unwrap()
    );
}

/// Regression test: `--yes` should merge into a non-empty output directory rather than wiping it.
/// Previously, `--yes` defaulted to `Overwrite`, which would call `remove_dir_all` on the output
/// directory, including when that directory was `$CWD`.
#[test]
fn yes_flag_merges_into_nonempty_dir() {
    let (_tempdir, dir) = testdir().unwrap();

    // Create an archive from a source directory
    let src = dir.join("src");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("new_file.txt"), "new content").unwrap();
    let archive = dir.join("archive.tar.gz");
    ouch!("-A", "c", &src, &archive);

    // Output directory already has a file and simulates a non-empty $CWD
    let output = dir.join("output");
    fs::create_dir_all(&output).unwrap();
    fs::write(output.join("important.txt"), "keep this").unwrap();

    crate::utils::cargo_bin()
        .current_dir(&output)
        .arg("decompress")
        .arg(&archive)
        .arg("--yes")
        .assert()
        .success();

    assert!(
        output.join("important.txt").exists(),
        "--yes wiped the output directory instead of merging"
    );
    assert!(
        output.join("archive").join("src").join("new_file.txt").exists(),
        "archive contents were not extracted into the basename subdir"
    );
}

/// `ouch d archive` with no `-d`/`--here` should extract into a basename-derived
/// subdirectory of the CWD (`./archive/`), not directly into the CWD. Pre-existing
/// CWD contents stay intact.
#[test]
fn decompress_default_creates_basename_subdir() {
    let (_tempdir, dir) = testdir().unwrap();

    let src = dir.join("src");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("file.txt"), "content").unwrap();
    let archive = dir.join("archive.tar.gz");
    ouch!("-A", "c", &src, &archive);

    let cwd = dir.join("cwd");
    fs::create_dir_all(&cwd).unwrap();
    fs::write(cwd.join("important.txt"), "keep this").unwrap();
    fs::copy(&archive, cwd.join("archive.tar.gz")).unwrap();

    crate::utils::cargo_bin()
        .current_dir(&cwd)
        .arg("decompress")
        .arg("archive.tar.gz")
        .assert()
        .success();

    assert!(cwd.join("important.txt").exists(), "pre-existing file was lost");
    assert!(
        cwd.join("archive").join("src").join("file.txt").exists(),
        "archive contents were not extracted into the basename subdir"
    );
    assert!(
        !cwd.join("src").join("file.txt").exists(),
        "archive contents leaked directly into the CWD instead of the subdir"
    );
}

/// When the archive's single root entry has the same name as the wrapper directory
/// (e.g. `testing.tar.gz` containing `testing/`), the duplicate is flattened: the
/// user gets `cwd/testing/...` rather than `cwd/testing/testing/...`.
#[test]
fn decompress_default_flattens_duplicate_basename_wrapper() {
    let (_tempdir, dir) = testdir().unwrap();

    let src = dir.join("testing");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("file.txt"), "content").unwrap();
    let archive = dir.join("testing.tar.gz");
    ouch!("-A", "c", &src, &archive);

    let cwd = dir.join("cwd");
    fs::create_dir_all(&cwd).unwrap();
    fs::copy(&archive, cwd.join("testing.tar.gz")).unwrap();

    crate::utils::cargo_bin()
        .current_dir(&cwd)
        .arg("decompress")
        .arg("testing.tar.gz")
        .assert()
        .success();

    assert!(
        cwd.join("testing").join("file.txt").exists(),
        "flattened content not present"
    );
    assert!(
        !cwd.join("testing").join("testing").exists(),
        "duplicate basename wrapper was not flattened"
    );
}

/// `--here` extracts directly into the current directory, like `tar -xf` and `unzip`.
/// No wrapper folder, no flatten, no overwrite prompt for pre-existing CWD contents.
#[test]
fn decompress_here_flag_extracts_into_cwd() {
    let (_tempdir, dir) = testdir().unwrap();

    let src = dir.join("src");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("file.txt"), "content").unwrap();
    let archive = dir.join("archive.tar.gz");
    ouch!("-A", "c", &src, &archive);

    let cwd = dir.join("cwd");
    fs::create_dir_all(&cwd).unwrap();
    fs::write(cwd.join("important.txt"), "keep this").unwrap();
    fs::copy(&archive, cwd.join("archive.tar.gz")).unwrap();

    crate::utils::cargo_bin()
        .current_dir(&cwd)
        .arg("decompress")
        .arg("archive.tar.gz")
        .arg("--here")
        .assert()
        .success();

    assert!(cwd.join("important.txt").exists(), "pre-existing file was lost");
    assert!(
        cwd.join("src").join("file.txt").exists(),
        "--here did not extract directly into CWD"
    );
    assert!(
        !cwd.join("archive").exists(),
        "--here unexpectedly created a wrapper subdirectory"
    );
}

/// Test that concatenated gzip streams are fully decompressed (issue #855)
#[test]
fn decompress_concatenated_gzip_streams() {
    use flate2::{Compression, write::GzEncoder};

    test_concatenated_streams("gz", |data| {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    });
}

/// Test that concatenated bzip2 streams are fully decompressed (related to issue #855)
#[test]
fn decompress_concatenated_bzip2_streams() {
    use bzip2::{Compression, write::BzEncoder};

    test_concatenated_streams("bz2", |data| {
        let mut encoder = BzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    });
}

/// When decompressing with `--dir out`, first `ouch` should create the new
/// folder, on a second call, it fails and asks whether or not it should be
/// overwritten, a third call with `--yes` should succeed.
#[test]
fn decompress_dir_flag_to_another_dir_and_overwrite() {
    let (_tempdir, dir) = testdir().unwrap();
    let input_folder = dir.join("folder");
    let input_file = input_folder.join("file");
    let output_file = dir.join("out/folder/file");
    let archive = dir.join("archive.zip");

    fs::create_dir(&input_folder).unwrap();
    fs::write(&input_file, "first write").unwrap();

    crate::utils::cargo_bin()
        .arg("compress")
        .arg(&input_folder)
        .arg(&archive)
        .assert()
        .success();

    // First decompress with `--dir out` — should succeed
    crate::utils::cargo_bin()
        .arg("decompress")
        .arg(&archive)
        .args(["--dir", "out"])
        .current_dir(dir)
        .assert()
        .success();

    assert_eq!("first write", fs::read_to_string(&output_file).unwrap());

    // Recreate archive, in case unpacking succeeds we'll see the new archive
    // contents instead
    fs::remove_file(&archive).unwrap();
    fs::remove_dir_all(&input_folder).unwrap();
    fs::create_dir(&input_folder).unwrap();
    fs::write(&input_file, "second write").unwrap();
    crate::utils::cargo_bin()
        .arg("compress")
        .arg(&input_folder)
        .arg(&archive)
        .assert()
        .success();

    // Decompressing again with `--dir out` — this fails due to directory
    // conflict, we also didn't pass `--yes`.
    crate::utils::cargo_bin()
        .arg("decompress")
        .arg(&archive)
        .args(["--dir", "out"])
        .current_dir(dir)
        .assert()
        .failure();

    assert_eq!("first write", fs::read_to_string(&output_file).unwrap());

    // Third decompress attempt, now pass `--yes` to accept overwriting.
    crate::utils::cargo_bin()
        .arg("decompress")
        .arg(&archive)
        .args(["--dir", "out", "--yes"])
        .current_dir(dir)
        .assert()
        .success();

    assert_eq!("second write", fs::read_to_string(&output_file).unwrap());
}

/// A single file extracted into an explicit --dir is conflict-checked on the file, not the directory
#[test]
fn decompress_single_file_dir_allows_non_empty_output_dir_with_no() {
    let (_tempdir, dir) = testdir().unwrap();

    fs::write(dir.join("a"), b"alpha").unwrap();
    crate::utils::cargo_bin()
        .args(["compress", "a", "a.gz", "--yes"])
        .current_dir(dir)
        .assert()
        .success();
    fs::remove_file(dir.join("a")).unwrap();

    fs::create_dir(dir.join("out")).unwrap();
    fs::write(dir.join("out").join("other-file"), b"keep").unwrap();

    crate::utils::cargo_bin()
        .args(["decompress", "a.gz", "--dir", "out", "--no"])
        .current_dir(dir)
        .assert()
        .success();

    assert_eq!("alpha", fs::read_to_string(dir.join("out").join("a")).unwrap());
    assert_eq!("keep", fs::read_to_string(dir.join("out").join("other-file")).unwrap());
}

/// Overwrite remains available when decompression conflicts with an actual file.
#[test]
fn decompress_single_file_conflict_can_be_overwritten() {
    let (_tempdir, dir) = testdir().unwrap();

    fs::write(dir.join("a"), "new content").unwrap();
    crate::utils::cargo_bin()
        .args(["compress", "a", "a.gz"])
        .current_dir(dir)
        .assert()
        .success();
    fs::remove_file(dir.join("a")).unwrap();

    fs::create_dir(dir.join("out")).unwrap();
    fs::write(dir.join("out").join("a"), "old content").unwrap();

    crate::utils::cargo_bin()
        .args(["decompress", "a.gz", "--dir", "out"])
        .current_dir(dir)
        .write_stdin("o\n")
        .assert()
        .success();

    assert_eq!("new content", fs::read_to_string(dir.join("out").join("a")).unwrap());
}

/// This test ensures the current behavior isn't modified by accident, even
/// if it's not the ideal behavior.
///
/// Decompressing with `--dir .` succeeds without asking questions once.
///
/// Non-ideal part: it also succeeds on the second call, without asking to
/// overwrite files, which is inconsistent with the behavior of `--dir` when
/// the given path is not `.` (or absolute path for CWD).
#[test]
fn decompress_dir_flag_current_dir_and_overwrite() {
    let (_tempdir, dir) = testdir().unwrap();
    let input_folder = dir.join("folder");
    let input_file = input_folder.join("file");
    // Decompressing with `--dir .` means the file will be overwritten at the same path
    let output_file = &input_file;
    let archive = dir.join("archive.zip");

    fs::create_dir(&input_folder).unwrap();
    fs::write(&input_file, "first write").unwrap();

    crate::utils::cargo_bin()
        .arg("compress")
        .arg(&input_folder)
        .arg(&archive)
        .assert()
        .success();

    // First decompress with `--dir .` asks before replacing the file
    crate::utils::cargo_bin()
        .arg("decompress")
        .arg(&archive)
        .args(["--dir", "."])
        .current_dir(dir)
        .write_stdin("o")
        .assert()
        .success();

    assert_eq!("first write", fs::read_to_string(output_file).unwrap());

    // Recreate archive, in case unpacking succeeds we'll see the new archive
    // contents instead
    fs::remove_file(&archive).unwrap();
    fs::remove_dir_all(&input_folder).unwrap();
    fs::create_dir(&input_folder).unwrap();
    fs::write(&input_file, "second write").unwrap();
    crate::utils::cargo_bin()
        .arg("compress")
        .arg(&input_folder)
        .arg(&archive)
        .assert()
        .success();

    // Decompressing again with `--dir .` asks before it replaces the file.
    // Answering overwrite keeps the file replaced.
    crate::utils::cargo_bin()
        .arg("decompress")
        .arg(&archive)
        .args(["--dir", "."])
        .current_dir(dir)
        .write_stdin("o")
        .assert()
        .success();

    assert_eq!("second write", fs::read_to_string(output_file).unwrap());
}

/// Test that concatenated lz4 frames are fully decompressed (related to issue #855)
#[test]
fn decompress_concatenated_lz4_frames() {
    use lz4_flex::frame::FrameEncoder;

    test_concatenated_streams("lz4", |data| {
        let mut encoder = FrameEncoder::new(Vec::new());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    });
}

/// A folder with the name of the output file asks for a new name and is kept.
#[test]
fn decompress_single_file_next_to_folder_with_same_name() {
    for args in [&["--here"][..], &["--dir", "."]] {
        let (_tempdir, dir) = testdir().unwrap();
        fs::write(dir.join("file"), "data").unwrap();
        ouch!("c", dir.join("file"), dir.join("file.gz"));
        fs::remove_file(dir.join("file")).unwrap();
        fs::create_dir(dir.join("file")).unwrap();

        crate::utils::cargo_bin()
            .current_dir(dir)
            .args(["decompress", "file.gz"])
            .args(args)
            .write_stdin("r")
            .assert()
            .success();
        assert!(dir.join("file").is_dir());
        assert_eq!("data", fs::read_to_string(dir.join("file_1")).unwrap());
    }
}

/// Damaged data must fail instead of giving wrong files and --remove keeps the archive.
#[test]
fn decompress_damaged_data_fails_and_keeps_archive() {
    let (_tempdir, dir) = testdir().unwrap();
    // Badly compressible content makes the flipped bit change file data
    let data: Vec<u8> = (0..50_000u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
        .collect();
    fs::write(dir.join("data"), data).unwrap();

    for format in ["zst", "lz4", "tar.gz", "tar.bz2", "tar.xz", "tar.zst", "tar.lz4"] {
        let archive = dir.join(format!("archive.{format}"));
        ouch!("c", dir.join("data"), &archive);
        let mut bytes = fs::read(&archive).unwrap();
        let middle = bytes.len() / 2;
        bytes[middle] ^= 1;
        fs::write(&archive, bytes).unwrap();

        crate::utils::cargo_bin()
            .current_dir(dir)
            .args(["--yes", "decompress", "--remove", "--dir", &format!("out-{format}")])
            .arg(&archive)
            .assert()
            .failure();
        assert!(archive.exists(), "{format}");
    }
}

/// Files in the legacy lz4 frame format (`lz4 -l`, used for Linux kernel images) must be
/// detected from their signature (issue #1104)
#[test]
fn decompress_lz4_legacy_frame_without_extension() {
    let (_tempdir, test_dir) = testdir().unwrap();
    let original_content = b"legacy lz4 frame content\n".repeat(64);

    // A legacy frame is its magic number followed by blocks prefixed with their compressed size
    let block = lz4_flex::block::compress(&original_content);
    let mut legacy_frame = 0x184C2102_u32.to_le_bytes().to_vec();
    legacy_frame.extend_from_slice(&(block.len() as u32).to_le_bytes());
    legacy_frame.extend_from_slice(&block);

    let input = test_dir.join("kernel");
    fs::write(&input, legacy_frame).unwrap();

    let output_dir = test_dir.join("output");
    crate::utils::cargo_bin()
        .arg("decompress")
        .arg(&input)
        .arg("--dir")
        .arg(&output_dir)
        .arg("--yes")
        .assert()
        .success();

    assert_eq!(fs::read(output_dir.join("kernel-output")).unwrap(), original_content);
}

/// Python writes modes without Unix file-type bits but a mode that locks out the owner is garbage.
#[test]
fn missing_file_type_unix_permissions() {
    let (_tempdir, test_dir) = testdir().unwrap();
    let bad_perms_zip = test_dir.join("bad_perms.zip");

    // The zip crate always ORs in S_IFREG, so write a normal entry first.
    {
        use zip::write::SimpleFileOptions;
        let file = std::fs::File::create(&bad_perms_zip).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        zip.start_file("test_file.txt", SimpleFileOptions::default()).unwrap();
        zip.write_all(b"hello world").unwrap();
        zip.start_file("garbage", SimpleFileOptions::default()).unwrap();
        zip.add_directory("folder", SimpleFileOptions::default()).unwrap();
        zip.finish().unwrap();
    }

    // Overwrite external_attributes in the central directory with permission bits but no S_IFMT.
    let mut bytes = std::fs::read(&bad_perms_zip).unwrap();
    let entries: Vec<_> = (0..bytes.len())
        .filter(|at| bytes[*at..].starts_with(b"PK\x01\x02"))
        .collect();
    for (cd, mode) in entries.into_iter().zip([0o777u32, 0o4032, 0o600]) {
        bytes[cd + 38..cd + 42].copy_from_slice(&(mode << 16).to_le_bytes());
    }
    std::fs::write(&bad_perms_zip, &bytes).unwrap();

    let out_dir = test_dir.join("out");
    crate::utils::cargo_bin()
        .arg("d")
        .arg(&bad_perms_zip)
        .arg("-d")
        .arg(&out_dir)
        .assert()
        .success();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(out_dir.join("test_file.txt"))
            .unwrap()
            .permissions()
            .mode();
        // The mode is applied, so the extracted file is owner-executable.
        assert_ne!(mode & 0o100, 0, "a zip mode without file-type bits must be applied");
        // And no setuid/setgid/sticky bits leak through.
        assert_eq!(mode & 0o7000, 0, "special bits must not be applied");
        let mode = std::fs::metadata(out_dir.join("garbage")).unwrap().permissions().mode();
        assert_ne!(mode & 0o400, 0, "the owner must be able to read the file");
        // The mode of a file would lock the folder and the folder stays private.
        let mode = std::fs::metadata(out_dir.join("folder")).unwrap().permissions().mode();
        assert_eq!(mode & 0o744, 0o700, "a folder must keep its execute bit");
    }
}

/// Zip entries carrying setuid/setgid/sticky bits must have them stripped, keeping only permission bits.
#[test]
fn zip_special_permission_bits_are_stripped() {
    let (_tempdir, test_dir) = testdir().unwrap();
    let suid_zip = test_dir.join("suid.zip");

    // The zip crate masks special bits away, so write a normal entry then patch the bytes.
    {
        use zip::write::SimpleFileOptions;
        let file = std::fs::File::create(&suid_zip).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        zip.start_file("test_file.txt", SimpleFileOptions::default()).unwrap();
        zip.write_all(b"hello world").unwrap();
        zip.finish().unwrap();
    }

    // Set external_attributes to S_IFREG | setuid | setgid | sticky | 0o777.
    let mut bytes = std::fs::read(&suid_zip).unwrap();
    let cd = bytes.windows(4).position(|w| w == [0x50, 0x4b, 0x01, 0x02]).unwrap();
    bytes[cd + 38..cd + 42].copy_from_slice(&((0o100000u32 | 0o7777) << 16).to_le_bytes());
    std::fs::write(&suid_zip, &bytes).unwrap();

    let out_dir = test_dir.join("out");
    crate::utils::cargo_bin()
        .arg("d")
        .arg(&suid_zip)
        .arg("-d")
        .arg(&out_dir)
        .assert()
        .success();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(out_dir.join("test_file.txt"))
            .unwrap()
            .permissions()
            .mode();
        // Permission bits are preserved minus the umask.
        let expected = crate::utils::umasked(0o777, test_dir);
        assert_eq!(
            mode & 0o777,
            expected,
            "permission bits must be preserved minus the umask"
        );
        // Setuid, setgid, and sticky bits are removed.
        assert_eq!(mode & 0o7000, 0, "special bits must be stripped");
    }
}

/// Tar modes lose special bits and get the umask applied
#[cfg(unix)]
#[test]
fn tar_modes_are_applied_minus_the_umask() {
    use std::os::unix::fs::PermissionsExt;

    let (_tempdir, test_dir) = testdir().unwrap();
    let archive = test_dir.join("modes.tar");
    let mut builder = tar::Builder::new(fs::File::create(&archive).unwrap());
    let mut append = |path: &str, entry_type: tar::EntryType, mode: u32| {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(entry_type);
        header.set_mode(mode);
        header.set_size(0);
        header.set_cksum();
        builder.append_data(&mut header, path, std::io::empty()).unwrap();
    };
    append("dir", tar::EntryType::Directory, 0o777);
    append("file", tar::EntryType::Regular, 0o7777);
    // A directory the owner cannot write must still be filled
    append("ro", tar::EntryType::Directory, 0o577);
    append("ro/file", tar::EntryType::Regular, 0o644);
    builder.into_inner().unwrap();

    let out_dir = test_dir.join("out");
    crate::utils::cargo_bin()
        .arg("d")
        .arg(&archive)
        .arg("-d")
        .arg(&out_dir)
        .assert()
        .success();

    let mode = |path: &str| fs::metadata(out_dir.join(path)).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode("dir"), crate::utils::umasked(0o777, test_dir));
    assert_eq!(mode("file"), crate::utils::umasked(0o777, test_dir));
    assert_eq!(mode("ro"), crate::utils::umasked(0o577, test_dir));
    assert_eq!(mode("ro/file"), crate::utils::umasked(0o644, test_dir));
}

/// Rar modes lose special bits and get the umask applied
#[cfg(all(unix, feature = "unrar"))]
#[test]
fn rar_modes_are_applied_minus_the_umask() {
    use std::os::unix::fs::PermissionsExt;

    let (_tempdir, test_dir) = testdir().unwrap();
    let mut archive = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    // Contains `setuid` with mode 4777
    archive.push("tests/data/setuid.rar");

    let out_dir = test_dir.join("out");
    crate::utils::cargo_bin()
        .arg("d")
        .arg(&archive)
        .arg("-d")
        .arg(&out_dir)
        .assert()
        .success();

    let mode = fs::metadata(out_dir.join("setuid")).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode, crate::utils::umasked(0o777, test_dir));
}

/// Folders made by the extraction get their stored modes and existing folders keep theirs
#[cfg(unix)]
#[test]
fn folder_modes_are_applied_to_new_folders_only() {
    use std::os::unix::fs::PermissionsExt;

    let (_tempdir, test_dir) = testdir().unwrap();
    let archive = test_dir.join("top.zip");
    let mut zip = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
    let options = |mode| zip::write::SimpleFileOptions::default().unix_permissions(mode);
    zip.add_directory("top/", options(0o700)).unwrap();
    // A read-only folder must still be filled
    zip.add_directory("top/ro/", options(0o555)).unwrap();
    zip.start_file("top/ro/file", options(0o600)).unwrap();
    zip.finish().unwrap();

    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o7777;

    // The folder made for the archive replaces top/top and takes its mode
    crate::utils::cargo_bin()
        .current_dir(test_dir)
        .arg("d")
        .arg(&archive)
        .assert()
        .success();
    let top = test_dir.join("top");
    assert_eq!(mode(&top), crate::utils::umasked(0o700, test_dir));
    assert_eq!(mode(&top.join("ro")), crate::utils::umasked(0o555, test_dir));
    assert_eq!(mode(&top.join("ro/file")), crate::utils::umasked(0o600, test_dir));

    let out = test_dir.join("out");
    fs::create_dir_all(out.join("top")).unwrap();
    fs::set_permissions(out.join("top"), std::fs::Permissions::from_mode(0o755)).unwrap();
    crate::utils::cargo_bin()
        .current_dir(&out)
        .arg("d")
        .arg(&archive)
        .arg("--here")
        .assert()
        .success();
    assert_eq!(mode(&out.join("top")), 0o755);
    assert_eq!(mode(&out.join("top/ro")), crate::utils::umasked(0o555, test_dir));

    // Let the test folder be removed
    for ro in [top.join("ro"), out.join("top/ro")] {
        fs::set_permissions(ro, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// 7z folders and files get the modes 7-Zip stores in their attributes
#[cfg(unix)]
#[test]
fn sevenz_modes_are_applied() {
    use std::os::unix::fs::PermissionsExt;

    use sevenz_rust2::{ArchiveEntry, ArchiveWriter};

    let (_tempdir, test_dir) = testdir().unwrap();
    let archive = test_dir.join("private.7z");
    // 7-Zip keeps the Unix mode in the high bits and marks it with 0x8000
    let with_mode = |mut entry: ArchiveEntry, mode: u32| {
        entry.has_windows_attributes = true;
        entry.windows_attributes = 0x8000 | (mode << 16);
        entry
    };
    let mut writer = ArchiveWriter::create(&archive).unwrap();
    let dir = with_mode(ArchiveEntry::new_directory("private"), 0o040700);
    writer.push_archive_entry::<&[u8]>(dir, None).unwrap();
    let file = with_mode(ArchiveEntry::new_file("private/file"), 0o100600);
    writer.push_archive_entry(file, Some(&b"data"[..])).unwrap();
    writer.finish().unwrap();

    let out = test_dir.join("out");
    crate::utils::cargo_bin()
        .arg("d")
        .arg(&archive)
        .arg("-d")
        .arg(&out)
        .assert()
        .success();
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode(&out.join("private")), crate::utils::umasked(0o700, test_dir));
    assert_eq!(mode(&out.join("private/file")), crate::utils::umasked(0o600, test_dir));
}

/// A symlink in a 7z is restored, but an unsafe one is left out and nothing is written through a symlink
#[cfg(unix)]
#[test]
fn sevenz_symlinks_are_restored_safely() {
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter};

    let (_tempdir, test_dir) = testdir().unwrap();
    let (archive, out, outside) = (
        test_dir.join("links.7z"),
        test_dir.join("out"),
        test_dir.join("outside"),
    );
    fs::create_dir(&outside).unwrap();
    fs::create_dir(&out).unwrap();
    fs::write(out.join("unsafe"), "mine").unwrap();
    std::os::unix::fs::symlink("old", out.join("safe")).unwrap();

    let mut writer = ArchiveWriter::create(&archive).unwrap();
    for (name, target) in [
        ("safe", "file"),
        ("unsafe", "../outside"),
        ("dir", outside.to_str().unwrap()),
    ] {
        let mut link = ArchiveEntry::new_file(name);
        link.has_windows_attributes = true;
        link.windows_attributes = 0x8000 | (0o120777 << 16);
        writer.push_archive_entry(link, Some(target.as_bytes())).unwrap();
    }
    for name in ["file", "dir/file"] {
        writer
            .push_archive_entry(ArchiveEntry::new_file(name), Some(&b"data"[..]))
            .unwrap();
    }
    writer.finish().unwrap();

    // Run without the sandbox so the checks in ouch itself are tested
    let assert = crate::utils::cargo_bin()
        .args(["--no-sandbox", "--yes", "decompress"])
        .arg(&archive)
        .arg("--dir")
        .arg(&out)
        .assert();
    let stderr = String::from_utf8_lossy(&assert.get_output().stderr);
    assert_eq!(stderr.matches("skipping symlink").count(), 1, "{stderr}");
    assert_eq!(fs::read_link(out.join("safe")).unwrap(), Path::new("file"));
    assert_eq!(fs::read_to_string(out.join("file")).unwrap(), "data");
    assert_eq!(fs::read_to_string(out.join("unsafe")).unwrap(), "mine");
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
}

/// A zip archive made by ouch stores the mode of each folder
#[cfg(unix)]
#[test]
fn zip_stores_folder_modes() {
    use std::os::unix::fs::PermissionsExt;

    let (_tempdir, test_dir) = testdir().unwrap();
    let folder = test_dir.join("private");
    fs::create_dir(&folder).unwrap();
    fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
    let archive = test_dir.join("private.zip");
    crate::utils::cargo_bin()
        .current_dir(test_dir)
        .arg("c")
        .arg("private")
        .arg(&archive)
        .assert()
        .success();

    let mut zip = zip::ZipArchive::new(fs::File::open(&archive).unwrap()).unwrap();
    let mode = zip.by_name("private/").unwrap().unix_mode().unwrap() & 0o7777;
    assert_eq!(mode, 0o700);
}

/// A single compressed or decompressed file keeps the exact mode of its input
#[cfg(unix)]
#[test]
fn single_file_keeps_the_input_mode() {
    use std::os::unix::fs::PermissionsExt;

    let (_tempdir, test_dir) = testdir().unwrap();
    let input = test_dir.join("shared");
    fs::write(&input, "data").unwrap();
    // Group write is kept even when the umask would remove it
    fs::set_permissions(&input, std::fs::Permissions::from_mode(0o464)).unwrap();
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o7777;

    let compressed = test_dir.join("shared.gz");
    crate::utils::cargo_bin()
        .arg("c")
        .arg(&input)
        .arg(&compressed)
        .assert()
        .success();
    assert_eq!(mode(&compressed), 0o464);

    let out = test_dir.join("out");
    crate::utils::cargo_bin()
        .arg("d")
        .arg(&compressed)
        .arg("-d")
        .arg(&out)
        .assert()
        .success();
    assert_eq!(mode(&out.join("shared")), 0o464);

    // The read-only output is replaced when the file is decompressed again
    crate::utils::cargo_bin()
        .args(["-y", "d"])
        .arg(&compressed)
        .arg("-d")
        .arg(&out)
        .assert()
        .success();
    assert_eq!(mode(&out.join("shared")), 0o464);
}

/// Zip entries compressed with Zstandard (method 93) must list and decompress (issue #1062).
#[test]
fn zip_with_zstd_entries() {
    let (_tempdir, test_dir) = testdir().unwrap();
    let zstd_zip = test_dir.join("zstd.zip");

    {
        use zip::{CompressionMethod, write::SimpleFileOptions};
        let file = std::fs::File::create(&zstd_zip).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Zstd);
        zip.start_file("test_file.txt", options).unwrap();
        zip.write_all(b"zstd in zip").unwrap();
        zip.finish().unwrap();
    }

    crate::utils::cargo_bin().arg("list").arg(&zstd_zip).assert().success();

    let out_dir = test_dir.join("out");
    crate::utils::cargo_bin()
        .arg("d")
        .arg(&zstd_zip)
        .arg("-d")
        .arg(&out_dir)
        .assert()
        .success();

    assert_eq!(
        "zstd in zip",
        fs::read_to_string(out_dir.join("test_file.txt")).unwrap()
    );
}

// Default mode decompression without --dir or --here is not tested elsewhere
// These lock in the layout where output goes into a new directory named after the archive

#[test]
fn decompress_single_file_default_mode_creates_named_directory() {
    let (_tempdir, dir) = testdir().unwrap();

    fs::write(dir.join("report.txt"), b"hello").unwrap();
    crate::utils::cargo_bin()
        .args(["compress", "report.txt", "report.txt.gz", "--yes"])
        .current_dir(dir)
        .assert()
        .success();
    fs::remove_file(dir.join("report.txt")).unwrap();

    crate::utils::cargo_bin()
        .args(["decompress", "report.txt.gz", "--yes"])
        .current_dir(dir)
        .assert()
        .success();

    // report.txt.gz becomes report/report.txt so the directory has no extension and the file keeps it
    assert!(dir.join("report").is_dir());
    assert_eq!(
        "hello",
        fs::read_to_string(dir.join("report").join("report.txt")).unwrap()
    );
    assert!(!dir.join("report.txt").is_dir());
}

#[test]
fn decompress_archive_default_mode_creates_named_directory() {
    let (_tempdir, dir) = testdir().unwrap();

    fs::create_dir(dir.join("payload")).unwrap();
    fs::write(dir.join("payload").join("a.txt"), b"a").unwrap();
    crate::utils::cargo_bin()
        .args(["compress", "payload", "bundle.tar", "--yes"])
        .current_dir(dir)
        .assert()
        .success();

    crate::utils::cargo_bin()
        .args(["decompress", "bundle.tar", "--yes"])
        .current_dir(dir)
        .assert()
        .success();

    assert!(dir.join("bundle").is_dir());
    assert_eq!(
        "a",
        fs::read_to_string(dir.join("bundle").join("payload").join("a.txt")).unwrap()
    );
}

// An archive whose only entry matches the wrapper name must not nest
// test.zip with a test/ folder must unpack to test/ and not test/test/
#[test]
fn decompress_archive_default_mode_does_not_duplicate_directory() {
    let (_tempdir, dir) = testdir().unwrap();

    fs::create_dir(dir.join("test")).unwrap();
    fs::write(dir.join("test").join("inner.txt"), b"y").unwrap();
    crate::utils::cargo_bin()
        .args(["compress", "test", "test.zip", "--yes"])
        .current_dir(dir)
        .assert()
        .success();
    fs::remove_dir_all(dir.join("test")).unwrap();

    crate::utils::cargo_bin()
        .args(["decompress", "test.zip", "--yes"])
        .current_dir(dir)
        .assert()
        .success();

    assert!(dir.join("test").join("inner.txt").is_file());
    assert!(!dir.join("test").join("test").exists());
}

// One run with the sandbox disabled. Checks basic functions and that the sandbox is really off.
#[cfg(target_os = "linux")]
#[test]
fn without_sandbox_runs_and_confirms_sandbox_is_off() {
    let (_tempdir, dir) = testdir().unwrap();
    let input = dir.join("data.txt");
    fs::write(&input, "no sandbox").unwrap();

    // Basic functions still work with the sandbox disabled.
    let archive = dir.join("out.tar.gz");
    crate::utils::cargo_bin()
        .arg("--no-sandbox")
        .arg("compress")
        .arg(&input)
        .arg(&archive)
        .arg("--yes")
        .assert()
        .success();
    let output = dir.join("out");
    crate::utils::cargo_bin()
        .arg("--no-sandbox")
        .arg("decompress")
        .arg(&archive)
        .arg("--dir")
        .arg(&output)
        .arg("--yes")
        .assert()
        .success();
    assert_eq!("no sandbox", fs::read_to_string(output.join("data.txt")).unwrap());

    // Sandbox is really off. With it active --follow-symlinks aborts so success proves it is disabled.
    crate::utils::cargo_bin()
        .arg("--no-sandbox")
        .arg("compress")
        .arg("--follow-symlinks")
        .arg(&input)
        .arg(dir.join("follow.tar"))
        .arg("--yes")
        .assert()
        .success();
}

// two inputs with the same basename must not silently merge into one target

#[test]
fn decompress_duplicate_basenames_skips_second_with_no() {
    let (_tempdir, dir) = testdir().unwrap();

    for (sub, content) in [("a", "AAA"), ("b", "BBB")] {
        fs::create_dir(dir.join(sub)).unwrap();
        fs::write(dir.join(sub).join("x.txt"), content).unwrap();
        crate::utils::cargo_bin()
            .args(["compress", "x.txt", "x.tar.gz", "--yes"])
            .current_dir(dir.join(sub))
            .assert()
            .success();
    }

    // the no flag answers the second conflict with skip
    crate::utils::cargo_bin()
        .args(["decompress", "a/x.tar.gz", "b/x.tar.gz", "--no"])
        .current_dir(dir)
        .assert()
        .success();

    // only the first input extracted and its content is intact
    assert_eq!("AAA", fs::read_to_string(dir.join("x").join("x.txt")).unwrap());
    assert!(!dir.join("x_1").exists());
}

#[test]
fn decompress_duplicate_basenames_prompts_and_renames() {
    let (_tempdir, dir) = testdir().unwrap();

    for (sub, content) in [("a", "AAA"), ("b", "BBB")] {
        fs::create_dir(dir.join(sub)).unwrap();
        fs::write(dir.join(sub).join("x.txt"), content).unwrap();
        crate::utils::cargo_bin()
            .args(["compress", "x.txt", "x.tar.gz", "--yes"])
            .current_dir(dir.join(sub))
            .assert()
            .success();
    }

    // the second input must hit the conflict question and get renamed
    crate::utils::cargo_bin()
        .args(["decompress", "a/x.tar.gz", "b/x.tar.gz"])
        .current_dir(dir)
        .write_stdin("r")
        .assert()
        .success();

    assert_eq!("AAA", fs::read_to_string(dir.join("x").join("x.txt")).unwrap());
    assert_eq!("BBB", fs::read_to_string(dir.join("x_1").join("x.txt")).unwrap());
}

// follow symlinks only passes when the sandbox is off so success proves gitignore disabled it
#[cfg(target_os = "linux")]
#[test]
fn gitignore_disables_sandbox_and_unlocks_follow_symlinks() {
    let (_tempdir, dir) = testdir().unwrap();
    let input = dir.join("data.txt");
    fs::write(&input, "tracked").unwrap();

    crate::utils::cargo_bin()
        .arg("compress")
        .arg("--gitignore")
        .arg("--follow-symlinks")
        .arg(&input)
        .arg(dir.join("out.tar"))
        .arg("--yes")
        .assert()
        .success();
}

/// A conflict that cannot be resolved because stdin is /dev/null must fail, not exit 0.
#[test]
fn decompress_conflict_with_dev_null_stdin_exits_nonzero() {
    use std::process::Stdio;

    let (_tempdir, dir) = testdir().unwrap();
    fs::create_dir(dir.join("d")).unwrap();
    fs::write(dir.join("d").join("f.txt"), b"hi").unwrap();

    crate::utils::cargo_bin()
        .current_dir(dir)
        .args(["compress", "d", "a.zip", "--yes"])
        .assert()
        .success();
    // first extraction creates ./a, so the next run hits a conflict
    crate::utils::cargo_bin()
        .current_dir(dir)
        .args(["decompress", "a.zip", "--yes"])
        .assert()
        .success();

    // stdin is /dev/null so the conflict cannot be answered; the run must fail instead of exiting 0
    let status = crate::utils::cargo_bin_command()
        .current_dir(dir)
        .args(["decompress", "a.zip"])
        .stdin(Stdio::null())
        .status()
        .unwrap();
    assert!(
        !status.success(),
        "decompress with an unresolvable conflict on /dev/null stdin must exit non-zero"
    );
}

/// Prompts must not read answers from an archive piped through stdin.
#[test]
fn decompress_from_stdin_never_reads_answers_from_the_archive() {
    let (_tempdir, dir) = testdir().unwrap();
    fs::write(dir.join("file.txt"), "new").unwrap();
    for format in ["7z", "tar"] {
        ouch!("-A", "c", dir.join("file.txt"), dir.join(format!("archive.{format}")));
    }

    // The memory use question takes its default answer
    crate::utils::cargo_bin()
        .current_dir(dir)
        .args(["d", "-", "--format", "7z", "-d", "out"])
        .pipe_stdin(dir.join("archive.7z"))
        .unwrap()
        .assert()
        .success();
    assert_eq!("new", fs::read_to_string(dir.join("out").join("file.txt")).unwrap());

    // A file conflict fails and keeps the existing file
    fs::write(dir.join("file.txt"), "old").unwrap();
    let output = crate::utils::cargo_bin()
        .current_dir(dir)
        .args(["d", "-", "--format", "tar", "--here"])
        .pipe_stdin(dir.join("archive.tar"))
        .unwrap()
        .assert()
        .failure();
    assert!(output.get_output().stderr.find(b"Stdin carries the archive").is_some());
    assert_eq!("old", fs::read_to_string(dir.join("file.txt")).unwrap());
}

// Merging into a folder must ask per file instead of replacing files silently.
#[test]
fn merging_into_a_folder_asks_before_replacing_each_file() {
    for ext in MainDirectoryExtension::iter() {
        let (_tempdir, dir) = testdir().unwrap();
        let archive = dir.join(format!("archive.{ext}"));
        let source = dir.join("src");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("data.txt"), "from archive").unwrap();

        crate::utils::cargo_bin()
            .args(["compress", source.join("data.txt").to_str().unwrap()])
            .arg(&archive)
            .assert()
            .success();

        let out = dir.join("out");
        fs::create_dir(&out).unwrap();
        fs::write(out.join("data.txt"), "original").unwrap();

        // Merge the folder and then skip the file that is already there.
        crate::utils::cargo_bin()
            .arg("decompress")
            .arg(&archive)
            .arg("-d")
            .arg(&out)
            .write_stdin("m\ns\n")
            .assert()
            .success();
        assert_eq!("original", fs::read_to_string(out.join("data.txt")).unwrap());

        // Answering overwrite replaces it.
        crate::utils::cargo_bin()
            .arg("decompress")
            .arg(&archive)
            .arg("-d")
            .arg(&out)
            .write_stdin("m\no\n")
            .assert()
            .success();
        assert_eq!("from archive", fs::read_to_string(out.join("data.txt")).unwrap());
    }
}

// Merging a rar into a folder must ask before it replaces a file.
#[cfg(feature = "unrar")]
#[test]
fn merging_a_rar_asks_before_replacing_each_file() {
    let (_tempdir, dir) = testdir().unwrap();
    let mut archive = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    archive.push("tests/data/testfile.rar5.rar");

    let out = dir.join("out");
    fs::create_dir(&out).unwrap();
    fs::write(out.join("testfile.txt"), "original").unwrap();

    // Merge into the existing directory, then skip the file that is already there.
    crate::utils::cargo_bin()
        .arg("decompress")
        .arg(&archive)
        .arg("-d")
        .arg(&out)
        .write_stdin("m\ns\n")
        .assert()
        .success();
    assert_eq!("original", fs::read_to_string(out.join("testfile.txt")).unwrap());

    // Merge into the existing directory, then overwrite the conflicting file.
    crate::utils::cargo_bin()
        .arg("decompress")
        .arg(&archive)
        .arg("-d")
        .arg(&out)
        .write_stdin("m\no\n")
        .assert()
        .success();
    assert_eq!("Testing 123\n", fs::read_to_string(out.join("testfile.txt")).unwrap());
}

/// A split 7z archive is listed and decompressed from its first volume and the remove option deletes only its volumes.
#[test]
fn split_7z_archive() {
    let (_tempdir, dir) = testdir().unwrap();
    crate::utils::create_split_7z(dir, &["archive.7z", "backup.tar.7z"]);
    // Same name pattern but after the end of the archive
    fs::write(dir.join("archive.7z.004"), "other").unwrap();

    let list = crate::utils::cargo_bin()
        .current_dir(dir)
        .args(["list", "archive.7z.001"])
        .assert()
        .success();
    assert!(list.get_output().stdout.find(b"data/file.txt").is_some());

    crate::utils::cargo_bin()
        .current_dir(dir)
        .args(["decompress", "archive.7z.001", "--remove"])
        .assert()
        .success();
    let file = dir.join("archive").join("data").join("file.txt");
    assert_eq!("split content", fs::read_to_string(file).unwrap());
    assert!((1..=3).all(|number| !dir.join(format!("archive.7z.{number:03}")).exists()));
    assert!(dir.join("archive.7z.004").exists());

    // An invalid archive name still finds the format by signature
    ouch!("-A", "d", dir.join("backup.tar.7z.001"), "-d", dir.join("backup"));
    let file = dir.join("backup").join("data").join("file.txt");
    assert_eq!("split content", fs::read_to_string(file).unwrap());
}

/// Passing every volume of a split 7z archive reads it once from its first volume.
#[test]
fn split_7z_archive_with_all_volumes() {
    let (_tempdir, dir) = testdir().unwrap();
    crate::utils::create_split_7z(dir, &["archive.7z"]);
    let volumes = ["archive.7z.001", "archive.7z.002", "archive.7z.003"];

    let list = crate::utils::cargo_bin()
        .current_dir(dir)
        .arg("list")
        .args(volumes)
        .assert()
        .success();
    assert!(list.get_output().stdout.find(b"data/file.txt").is_some());

    crate::utils::cargo_bin()
        .current_dir(dir)
        .arg("decompress")
        .args(volumes)
        .arg("--remove")
        .assert()
        .success();
    let file = dir.join("archive").join("data").join("file.txt");
    assert_eq!("split content", fs::read_to_string(file).unwrap());
    assert!(volumes.iter().all(|volume| !dir.join(volume).exists()));
}

/// An entry never replaces a later volume of its archive.
#[test]
fn split_7z_entry_never_replaces_a_volume() {
    let (_tempdir, dir) = testdir().unwrap();
    fs::create_dir(dir.join("src")).unwrap();
    fs::write(dir.join("src/a.7z.002"), "entry").unwrap();
    ouch!("c", dir.join("src/a.7z.002"), dir.join("a.7z"));
    let archive = fs::read(dir.join("a.7z")).unwrap();
    let (first, second) = archive.split_at(archive.len() / 2);
    fs::write(dir.join("a.7z.001"), first).unwrap();
    fs::write(dir.join("a.7z.002"), second).unwrap();

    crate::utils::cargo_bin()
        .current_dir(dir)
        .args(["--yes", "d", "--here", "a.7z.001"])
        .assert()
        .failure();
    assert_eq!(second, fs::read(dir.join("a.7z.002")).unwrap());
}

// --remove keeps the archive while an entry is skipped and removes it after a full unpack
#[test]
fn remove_keeps_archive_with_skipped_entries() {
    for ext in ["tar", "zip", "7z"] {
        let (_tempdir, dir) = testdir().unwrap();
        let archive = format!("a.{ext}");
        fs::write(dir.join("f"), "new").unwrap();
        crate::utils::cargo_bin()
            .args(["compress", "f", &archive])
            .current_dir(dir)
            .assert()
            .success();
        fs::create_dir(dir.join("out")).unwrap();
        fs::write(dir.join("out/f"), "old").unwrap();

        // Merge the folder and skip the file that is already there
        crate::utils::cargo_bin()
            .args(["decompress", &archive, "-d", "out", "--remove"])
            .current_dir(dir)
            .write_stdin("m\ns\n")
            .assert()
            .success();
        assert!(dir.join(&archive).exists(), "{ext} removed after a skip");
        assert_eq!("old", fs::read_to_string(dir.join("out/f")).unwrap());

        crate::utils::cargo_bin()
            .args(["decompress", &archive, "-d", "full", "--remove"])
            .current_dir(dir)
            .assert()
            .success();
        assert!(!dir.join(&archive).exists(), "{ext} kept after a full unpack");
    }
}

// --remove keeps a zip whose entry was refused as unsafe
#[test]
fn remove_keeps_archive_with_unsafe_entries() {
    let (_tempdir, dir) = testdir().unwrap();
    let mut zip = zip::ZipWriter::new(std::fs::File::create(dir.join("a.zip")).unwrap());
    for name in ["../escape", "safe"] {
        zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(b"data").unwrap();
    }
    zip.finish().unwrap();

    crate::utils::cargo_bin()
        .args(["decompress", "a.zip", "-d", "out", "--remove"])
        .current_dir(dir)
        .assert()
        .success();
    assert!(dir.join("a.zip").exists());
    assert!(!dir.join("escape").exists());
    assert!(dir.join("out/safe").exists());
}

// --remove keeps joined tars because only the first one is extracted
#[test]
fn remove_keeps_joined_tars() {
    for format in ["tar", "tar.gz"] {
        let (_tempdir, dir) = testdir().unwrap();
        let mut joined = Vec::new();
        for name in ["a", "b"] {
            fs::write(dir.join(name), name).unwrap();
            let archive = dir.join(format!("{name}.{format}"));
            ouch!("c", dir.join(name), &archive);
            joined.extend(fs::read(archive).unwrap());
        }
        let joined_tars = dir.join(format!("joined.{format}"));
        fs::write(&joined_tars, joined).unwrap();
        ouch!("d", "--remove", &joined_tars, "--dir", dir.join("out"));
        assert!(joined_tars.exists(), "{format}");

        // A single tar has only zeros after its end
        let single_tar = dir.join(format!("a.{format}"));
        ouch!("d", "--remove", &single_tar, "--dir", dir.join("out"));
        assert!(!single_tar.exists(), "{format}");
    }
}

// --remove keeps a tar with a fifo
#[test]
fn remove_handles_special_tar_entries() {
    let (_tempdir, dir) = testdir().unwrap();
    for (name, entry_type, data, kept) in [
        ("fifo.tar", tar::EntryType::Fifo, &b""[..], true),
        ("global.tar", tar::EntryType::XGlobalHeader, &b""[..], false),
        ("dumpdir.tar", tar::EntryType::new(b'D'), &b""[..], true),
    ] {
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(entry_type);
        header.set_size(data.len() as u64);
        builder
            .append_data(&mut header, name.replace(".tar", ""), data)
            .unwrap();
        fs::write(dir.join(name), builder.into_inner().unwrap()).unwrap();

        let output = crate::utils::cargo_bin()
            .args(["decompress", name, "--here", "--remove"])
            .current_dir(dir)
            .unwrap();
        assert_eq!(kept, dir.join(name).exists(), "{name}");
        // A skipped entry is reported
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(kept, stderr.contains("Skipped"), "{name}: {stderr}");
    }
}

// Extraction must replace a symlink in the output folder instead of writing through it
#[cfg(unix)]
#[test]
fn extraction_never_writes_through_a_symlink_in_the_output_folder() {
    let (_tempdir, dir) = testdir().unwrap();
    let src = dir.join("src");
    fs::create_dir_all(src.join("sub")).unwrap();
    fs::write(src.join("file.txt"), "archive").unwrap();
    fs::write(src.join("sub").join("inner.txt"), "archive").unwrap();

    for format in ["tar", "zip", "7z", "gz"] {
        // a single gz file decompresses to file.txt, the archives also hold sub/inner.txt
        let (archive, inputs): (_, &[&str]) = if format == "gz" {
            (dir.join("file.txt.gz"), &["file.txt"])
        } else {
            (dir.join(format!("archive.{format}")), &["file.txt", "sub"])
        };
        crate::utils::cargo_bin()
            .current_dir(&src)
            .arg("compress")
            .args(inputs)
            .arg(&archive)
            .assert()
            .success();

        let outside = dir.join(format!("outside-{format}"));
        fs::create_dir_all(outside.join("sub")).unwrap();
        fs::write(outside.join("secret"), "secret").unwrap();
        let out = dir.join(format!("out-{format}"));
        fs::create_dir(&out).unwrap();
        std::os::unix::fs::symlink(outside.join("secret"), out.join("file.txt")).unwrap();
        std::os::unix::fs::symlink(outside.join("sub"), out.join("sub")).unwrap();

        // run without the sandbox so the checks in ouch itself are tested, a refused entry may fail the run
        let _ = crate::utils::cargo_bin_command()
            .args(["--no-sandbox", "--yes", "decompress"])
            .arg(&archive)
            .arg("--dir")
            .arg(&out)
            .status()
            .unwrap();

        assert_eq!(
            "secret",
            fs::read_to_string(outside.join("secret")).unwrap(),
            "{format}"
        );
        assert_eq!(0, fs::read_dir(outside.join("sub")).unwrap().count(), "{format}");
    }
}

// Compressing onto one of the inputs must not overwrite it.
#[test]
fn compress_output_is_input_keeps_file() {
    let (_tempdir, dir) = testdir().unwrap();

    fs::write(dir.join("in.tar"), "precious").unwrap();

    crate::utils::cargo_bin()
        .current_dir(dir)
        .args(["compress", "--yes", "in.tar", "in.tar"])
        .assert()
        .failure()
        .code(1);

    assert_eq!("precious", fs::read_to_string(dir.join("in.tar")).unwrap());
}

#[test]
fn compress_multiple_files_with_misplaced_archive_format_flag_reports_position() {
    let (_tempdir, dir) = testdir().unwrap();
    fs::write(dir.join("a.txt"), "a").unwrap();
    fs::write(dir.join("b.txt"), "b").unwrap();

    let output = crate::utils::cargo_bin()
        .current_dir(dir)
        .args(["compress", "a.txt", "b.txt", "archive", "--format", "gz.tar"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Found the format 'tar' in an incorrect position."),
        "unexpected stderr: {stderr}"
    );
    assert!(
        !stderr.contains("--format tar.gz.tar"),
        "should not suggest invalid --format tar.gz.tar: {stderr}"
    );
    assert!(
        stderr.contains("Otherwise, remove the last 'tar' from --format."),
        "unexpected stderr: {stderr}"
    );
    assert!(
        !stderr.contains(r#"remove the last 'tar' from "archive""#),
        "output name has no 'tar', hint should point to --format: {stderr}"
    );
}

/// Answering merge or skip keeps an existing single file because it is never merged into.
#[test]
fn decompress_single_file_conflict_keeps_existing_file() {
    let (_tempdir, dir) = testdir().unwrap();
    fs::write(dir.join("f.txt"), "new").unwrap();
    ouch!("c", dir.join("f.txt"), dir.join("f.txt.gz"));
    fs::write(dir.join("f.txt"), "old").unwrap();
    fs::create_dir(dir.join("f")).unwrap();
    fs::write(dir.join("f/f.txt"), "old").unwrap();

    for (args, answers) in [(&["--here"][..], "m\n"), (&[][..], "m\ns\n")] {
        let _ = crate::utils::cargo_bin()
            .current_dir(dir)
            .args(["decompress", "f.txt.gz"])
            .args(args)
            .write_stdin(answers)
            .output()
            .unwrap();
    }

    assert_eq!("old", fs::read_to_string(dir.join("f.txt")).unwrap());
    assert_eq!("old", fs::read_to_string(dir.join("f/f.txt")).unwrap());
}

/// Overwriting a single file replaces the link, not the data behind a hard link.
#[test]
fn decompress_single_file_overwrite_keeps_hard_link_target() {
    let (_tempdir, dir) = testdir().unwrap();
    fs::write(dir.join("f.txt"), "new").unwrap();
    ouch!("c", dir.join("f.txt"), dir.join("f.txt.gz"));
    fs::write(dir.join("other"), "keep").unwrap();
    fs::remove_file(dir.join("f.txt")).unwrap();
    fs::hard_link(dir.join("other"), dir.join("f.txt")).unwrap();

    ouch!("d", dir.join("f.txt.gz"), "--dir", dir);

    assert_eq!("keep", fs::read_to_string(dir.join("other")).unwrap());
    assert_eq!("new", fs::read_to_string(dir.join("f.txt")).unwrap());
}

/// Hard links use the new name of a renamed file.
#[cfg(unix)]
#[test]
fn decompress_hard_link_to_renamed_file() {
    let (_tempdir, dir) = testdir().unwrap();
    fs::create_dir(dir.join("in")).unwrap();
    fs::write(dir.join("in/a"), "new").unwrap();
    fs::hard_link(dir.join("in/a"), dir.join("in/b")).unwrap();
    ouch!("c", dir.join("in/a"), dir.join("in/b"), dir.join("links.tar"));
    fs::write(dir.join("a"), "old").unwrap();

    crate::utils::cargo_bin()
        .current_dir(dir)
        .args(["decompress", "--here", "links.tar"])
        .write_stdin("r\n")
        .assert()
        .success();

    for (name, content) in [("a", "old"), ("a_1", "new"), ("b", "new")] {
        assert_eq!(content, fs::read_to_string(dir.join(name)).unwrap(), "{name}");
    }
}

/// An entry named like an input is skipped, the run fails and --remove keeps the archive.
#[test]
fn decompress_entry_never_replaces_input() {
    for format in ["tar", "zip", "7z"] {
        let (_tempdir, dir) = testdir().unwrap();
        let name = format!("self.{format}");
        fs::create_dir(dir.join("src")).unwrap();
        fs::write(dir.join("src").join(&name), "entry").unwrap();
        ouch!("c", dir.join("src").join(&name), dir.join(&name));
        let before = fs::read(dir.join(&name)).unwrap();

        crate::utils::cargo_bin()
            .current_dir(dir)
            .args(["--yes", "decompress", "--here", "--remove", &name])
            .assert()
            .failure();

        assert_eq!(before, fs::read(dir.join(&name)).unwrap(), "{format}");
    }
}

/// Two archives with the same entry in one folder must not replace each other's files.
#[test]
fn decompress_archives_into_one_folder_keep_each_other() {
    for format in ["tar", "zip", "7z"] {
        let (_tempdir, dir) = testdir().unwrap();
        for name in ["a", "b"] {
            fs::create_dir(dir.join(name)).unwrap();
            fs::write(dir.join(name).join("x"), name).unwrap();
            ouch!("c", dir.join(name).join("x"), dir.join(format!("{name}.{format}")));
        }

        crate::utils::cargo_bin()
            .current_dir(dir)
            .args(["--no", "decompress", "--here", "--remove"])
            .args([format!("a.{format}"), format!("b.{format}")])
            .assert()
            .success();

        assert_eq!("a", fs::read_to_string(dir.join("x")).unwrap(), "{format}");
        assert!(dir.join(format!("b.{format}")).exists(), "{format}");
    }
}

/// --remove is ignored when --yes lets archives in one folder replace each other's files.
#[test]
fn remove_with_yes_keeps_archives_in_one_folder() {
    let (_tempdir, dir) = testdir().unwrap();
    let archives = ["a.tar", "b.zip"].map(|name| dir.join(name));
    fs::write(dir.join("x"), "").unwrap();
    for archive in &archives {
        ouch!("c", dir.join("x"), archive);
    }

    ouch!("d", "--remove", &archives[0], &archives[1], "--dir", dir.join("out"));
    assert!(archives.iter().all(|archive| archive.exists()));

    // Without --dir every archive gets its own folder
    crate::utils::cargo_bin()
        .current_dir(dir)
        .args(["--yes", "decompress", "--remove", "a.tar", "b.zip"])
        .assert()
        .success();
    assert!(!archives.iter().any(|archive| archive.exists()));
}

/// Decompressing with --format into the input folder keeps the input.
#[test]
fn decompress_with_format_keeps_input() {
    let (_tempdir, dir) = testdir().unwrap();
    fs::write(dir.join("data"), "content").unwrap();
    ouch!("c", dir.join("data"), dir.join("data.gz"));
    fs::rename(dir.join("data.gz"), dir.join("x")).unwrap();
    let before = fs::read(dir.join("x")).unwrap();

    crate::utils::cargo_bin()
        .current_dir(dir)
        .args(["--yes", "decompress", "--here", "--format", "gz", "x"])
        .assert()
        .success();

    assert_eq!(before, fs::read(dir.join("x")).unwrap());
    assert_eq!("content", fs::read_to_string(dir.join("x-output")).unwrap());

    // In another folder the output keeps the name of the input wherever the other inputs are
    let (output, other) = (dir.join("output"), dir.join("output/other"));
    fs::create_dir(&output).unwrap();
    fs::write(&other, before).unwrap();
    ouch!("d", "--format", "gz", dir.join("x"), &other, "--dir", &output);
    assert_eq!("content", fs::read_to_string(output.join("x")).unwrap());
    assert_eq!("content", fs::read_to_string(output.join("other-output")).unwrap());
}

/// With --yes an old output is only replaced when its own input is decompressed.
#[test]
fn decompress_failed_input_keeps_old_outputs_of_later_inputs() {
    let (_tempdir, dir) = testdir().unwrap();
    fs::write(dir.join("f.txt"), "new").unwrap();
    ouch!("c", dir.join("f.txt"), dir.join("f.txt.gz"));
    fs::write(dir.join("f.txt"), "old").unwrap();
    fs::write(dir.join("a.gz"), "not gzip").unwrap();

    crate::utils::cargo_bin()
        .current_dir(dir)
        .args(["--yes", "--threads", "1", "decompress", "a.gz", "f.txt.gz", "--here"])
        .assert()
        .failure();

    assert_eq!("old", fs::read_to_string(dir.join("f.txt")).unwrap());
}

/// The output folder with --format is named like the input without its extensions.
#[test]
fn decompress_with_format_names_output_folder() {
    let (_tempdir, dir) = testdir().unwrap();
    fs::create_dir(dir.join("src")).unwrap();
    fs::write(dir.join("src/f.txt"), "content").unwrap();
    ouch!("c", dir.join("src/f.txt"), dir.join("a.tar.gz"));
    fs::copy(dir.join("a.tar.gz"), dir.join("data")).unwrap();
    let before = fs::read(dir.join("data")).unwrap();

    for (input, output) in [("a.tar.gz", "a"), ("data", "data-output")] {
        crate::utils::cargo_bin()
            .current_dir(dir)
            .args(["decompress", input, "--format", "tar.gz"])
            .assert()
            .success();
        assert_eq!("content", fs::read_to_string(dir.join(output).join("f.txt")).unwrap());
        assert_eq!(before, fs::read(dir.join(input)).unwrap());
    }
}

/// Single files share a folder inside the current folder and never replace a file that has its name.
#[test]
fn decompress_rotated_logs() {
    let (_tempdir, dir) = testdir().unwrap();
    let cases = [
        ("app.log.1", "app.log.1"),
        ("app.log.2", "app.log.2"),
        ("web.log.1", "web.log"),
        ("web.log.2", "web.log"),
        ("..x", "..x"),
    ];
    for (name, _) in cases {
        fs::write(dir.join(name), name).unwrap();
        ouch!("c", dir.join(name), dir.join(format!("{name}.gz")));
        fs::remove_file(dir.join(name)).unwrap();
    }
    fs::write(dir.join("app.log"), "current").unwrap();

    crate::utils::cargo_bin()
        .current_dir(dir)
        .arg("decompress")
        .args(cases.map(|(name, _)| format!("{name}.gz")))
        .assert()
        .success();

    for (name, folder) in cases {
        assert_eq!(name, fs::read_to_string(dir.join(folder).join(name)).unwrap());
    }
    assert_eq!("current", fs::read_to_string(dir.join("app.log")).unwrap());
}

/// ouch cannot create rar archives and keeps an old one.
#[test]
fn compress_to_rar_keeps_old_archive() {
    let (_tempdir, dir) = testdir().unwrap();
    fs::write(dir.join("f"), "content").unwrap();
    fs::write(dir.join("old.rar"), "old").unwrap();

    crate::utils::cargo_bin()
        .args(["--yes", "compress"])
        .args([dir.join("f"), dir.join("old.rar")])
        .assert()
        .failure();
    assert_eq!("old", fs::read_to_string(dir.join("old.rar")).unwrap());
}

/// A link that cannot be extracted is left out and does not cost an old file.
#[test]
fn decompress_leaves_out_bad_links() {
    let (_tempdir, dir) = testdir().unwrap();
    let mut tar = tar::Builder::new(fs::File::create(dir.join("a.tar")).unwrap());
    let mut header = tar::Header::new_gnu();
    header.set_size(0);
    for (kind, name, target) in [
        (tar::EntryType::Link, "f", "missing"),
        (tar::EntryType::Link, "f", "../outside"),
        (tar::EntryType::Symlink, "f", "../outside"),
        (tar::EntryType::Symlink, "unlisted/link", "f"),
    ] {
        header.set_entry_type(kind);
        tar.append_link(&mut header, name, target).unwrap();
    }
    tar.into_inner().unwrap();

    let mut zip = zip::ZipWriter::new(fs::File::create(dir.join("a.zip")).unwrap());
    let options = zip::write::SimpleFileOptions::default();
    zip.add_symlink("f", "../outside", options).unwrap();
    zip.add_symlink("unlisted/link", "f", options).unwrap();
    zip.finish().unwrap();

    for archive in ["a.tar", "a.zip"] {
        let out = dir.join(format!("{archive}-out"));
        fs::create_dir(&out).unwrap();
        fs::write(out.join("f"), "mine").unwrap();
        crate::utils::cargo_bin()
            .args(["decompress", "--yes"])
            .args([&dir.join(archive), Path::new("--dir"), &out])
            .assert()
            .failure();
        assert_eq!("mine", fs::read_to_string(out.join("f")).unwrap());
        // Windows can refuse this link too
        assert!(cfg!(windows) || out.join("unlisted/link").is_symlink());
    }
}

/// Absolute names from tar -P are extracted below the output folder and links get their folder too.
#[cfg(unix)]
#[test]
fn decompress_tar_with_absolute_names() {
    let (_tempdir, dir) = testdir().unwrap();
    let mut tar = tar::Builder::new(fs::File::create(dir.join("a.tar")).unwrap());
    for (name, target, kind) in [
        ("/a/f", "", tar::EntryType::Regular),
        ("/b/hard", "/a/f", tar::EntryType::Link),
        ("/c/soft", "../a/f", tar::EntryType::Symlink),
    ] {
        // The tar crate refuses to write absolute names
        let mut header = tar::Header::new_gnu();
        let gnu = header.as_gnu_mut().unwrap();
        gnu.name[..name.len()].copy_from_slice(name.as_bytes());
        gnu.linkname[..target.len()].copy_from_slice(target.as_bytes());
        header.set_entry_type(kind);
        header.set_mode(0o644);
        header.set_size(0);
        header.set_cksum();
        tar.append(&header, std::io::empty()).unwrap();
    }
    tar.into_inner().unwrap();

    ouch!("d", dir.join("a.tar"), "--dir", dir.join("out"));
    assert!(dir.join("out/b/hard").is_file());
    assert!(dir.join("out/c/soft").is_symlink());
}

/// A later entry of a tar replaces an earlier one but never a file of the user without a question.
#[test]
fn decompress_tar_with_repeated_entries() {
    let (_tempdir, dir) = testdir().unwrap();
    let mut tar = tar::Builder::new(fs::File::create(dir.join("a.tar")).unwrap());
    let mut header = tar::Header::new_gnu();
    header.set_mode(0o644);
    header.set_size(3);
    for content in ["old", "new"] {
        tar.append_data(&mut header, "f", content.as_bytes()).unwrap();
    }
    // tar stores a file that is given twice as a link to itself
    header.set_entry_type(tar::EntryType::Link);
    header.set_size(0);
    tar.append_link(&mut header, "f", "f").unwrap();
    // A file can become a folder between two runs of tar -r
    header.set_entry_type(tar::EntryType::Regular);
    tar.append_data(&mut header, "g", std::io::empty()).unwrap();
    header.set_mode(0o755);
    header.set_entry_type(tar::EntryType::Directory);
    tar.append_data(&mut header, "g", std::io::empty()).unwrap();
    tar.into_inner().unwrap();

    for (option, old, file, content) in [
        ("--yes", "", "f", "new"),
        ("--no", "", "f", "new"),
        ("--yes", "mine", "f", "new"),
        ("--no", "mine", "f", "mine"),
        // The question comes once and the later entries follow to the new name
        ("--quiet", "mine", "f_1", "new"),
    ] {
        let out = dir.join(format!("out{option}{old}"));
        fs::create_dir(&out).unwrap();
        if !old.is_empty() {
            fs::write(out.join("f"), old).unwrap();
        }
        crate::utils::cargo_bin()
            .current_dir(&out)
            .args(["decompress", "../a.tar", "--here", option])
            .write_stdin("r\n")
            .assert()
            .success();
        assert_eq!(content, fs::read_to_string(out.join(file)).unwrap(), "{option} {old}");
        assert!(out.join("g").is_dir());
    }
}

/// A failed write of a sparse entry stops the extraction and later entries are not extracted.
#[cfg(target_os = "linux")]
#[test]
fn decompress_tar_stops_when_sparse_write_fails() {
    const DATA: usize = 4 << 20;
    let (_tempdir, dir) = testdir().unwrap();
    let mut tar = tar::Builder::new(fs::File::create(dir.join("a.tar")).unwrap());
    // A GNU sparse entry with one chunk of data, written by hand because the tar crate only reads them
    let mut header = tar::Header::new_gnu();
    let gnu = header.as_gnu_mut().unwrap();
    gnu.sparse[0].offset.copy_from_slice(b"00000000000\0");
    gnu.sparse[0]
        .numbytes
        .copy_from_slice(format!("{DATA:011o}\0").as_bytes());
    gnu.set_real_size(DATA as u64);
    header.set_entry_type(tar::EntryType::GNUSparse);
    header.set_mode(0o644);
    header.set_size(DATA as u64);
    tar.append_data(
        &mut header,
        "sparse",
        std::io::Read::take(std::io::repeat(1), DATA as u64),
    )
    .unwrap();
    let mut header = tar::Header::new_gnu();
    header.set_mode(0o644);
    header.set_size(5);
    tar.append_data(&mut header, "later", "later".as_bytes()).unwrap();
    tar.into_inner().unwrap();

    // The file size limit makes the write fail while the archive stays whole.
    // It is in blocks of 512 or 1024 bytes and the data is far larger than 64 blocks.
    let ouch = crate::utils::cargo_bin_command();
    let output = std::process::Command::new("sh")
        .current_dir(&dir)
        .arg("-c")
        .arg("trap '' XFSZ; ulimit -f 64; exec \"$@\" decompress a.tar --dir out --yes")
        .arg("sh")
        .arg(ouch.get_program())
        // Holds the path of ouch when CI uses a runner like qemu
        .args(ouch.get_args())
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    // The write started and was cut
    let written = fs::metadata(dir.join("out/sparse")).unwrap().len();
    assert!(written < DATA as u64, "{written}");
    assert!(!dir.join("out/later").exists());
}

/// Empty files have no data stream in a 7z.
#[test]
fn sevenz_stores_empty_files_without_a_stream() {
    let (_tempdir, dir) = testdir().unwrap();
    fs::create_dir(dir.join("d")).unwrap();
    fs::write(dir.join("d/full"), "content").unwrap();
    fs::write(dir.join("d/empty"), "").unwrap();

    ouch!("c", dir.join("d"), dir.join("a.7z"));
    let archive = sevenz_rust2::Archive::open(dir.join("a.7z")).unwrap();
    for entry in archive.files {
        assert_eq!(entry.name() == "d/full", entry.has_stream());
    }
}

/// Canonical paths on a share start with `\\?\UNC\` on Windows.
#[cfg(windows)]
#[test]
fn network_share_paths() {
    let (_tempdir, dir) = testdir().unwrap();
    // Windows shares `C:` as `\\localhost\C$`, but only administrators can open it
    let share = PathBuf::from(format!(r"\\localhost\{}", dir.to_str().unwrap().replace(':', "$")));
    if !share.is_dir() {
        eprintln!("skipped, {} is not reachable", share.display());
        return;
    }
    let before = &share.join("before");
    fs::create_dir(before).unwrap();
    fs::write(before.join("file"), "content").unwrap();

    for ext in MainDirectoryExtension::iter() {
        let archive = &share.join(format!("archive.{ext}"));
        let after = &share.join(format!("after-{ext}"));
        ouch!("c", before, archive);
        ouch!("l", archive);
        ouch!("d", archive, "-d", after);
        assert_same_directory(before, after.join("before"), false);
    }

    // The current folder is canonicalized too
    crate::utils::cargo_bin()
        .args(["d", "archive.zip", "--yes"])
        .current_dir(&share)
        .assert()
        .success();
    assert_same_directory(before, share.join("archive/before"), false);
}
