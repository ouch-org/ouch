// This warning is unavoidable when reusing testing utils.
#![allow(dead_code)]

use std::{
    env,
    io::{self, Write},
    path::{Path, PathBuf},
};

use assert_cmd::Command;
use fs_err as fs;
use rand::{Rng, RngCore};

/// Run ouch with the provided arguments, returns [`assert_cmd::Output`]
#[macro_export]
macro_rules! ouch {
    ($($e:expr),*) => {
        $crate::utils::cargo_bin()
            $(.arg($e))*
            .arg("--yes")
            .unwrap()
    }
}

pub fn cargo_bin() -> Command {
    Command::from_std(cargo_bin_command())
}

/// Like [`cargo_bin`] but returns a `std::process::Command`, so callers can set stdin/stdout.
pub fn cargo_bin_command() -> std::process::Command {
    let bin = assert_cmd::cargo::cargo_bin("ouch");
    let mut cmd = env::vars()
        .find(|(k, _)| k.starts_with("CARGO_TARGET_") && k.ends_with("_RUNNER"))
        .map(|(_, runner)| {
            let mut parts = runner.split_whitespace();
            let mut cmd = std::process::Command::new(parts.next().unwrap());
            cmd.args(parts).arg(&bin);
            cmd
        })
        .unwrap_or_else(|| std::process::Command::new(&bin));
    // Run the whole suite with the sandbox enabled.
    // Clear any inherited OUCH_NO_SANDBOX so a stray value cannot disable it.
    cmd.env_remove("OUCH_NO_SANDBOX");
    // A compress password from the shell would make tar and other formats fail
    cmd.env_remove("OUCH_COMPRESS_PASSWORD");
    cmd
}

pub fn testdir() -> io::Result<(tempfile::TempDir, &'static Path)> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().to_path_buf().into_boxed_path();
    Ok((dir, Box::leak(path)))
}

/// Compresses `data/file.txt` to a 7z archive split into three volumes for each name.
pub fn create_split_7z(dir: &Path, names: &[&str]) {
    fs::create_dir(dir.join("data")).unwrap();
    fs::write(dir.join("data").join("file.txt"), "split content").unwrap();
    cargo_bin()
        .args(["-A", "c"])
        .arg(dir.join("data"))
        .arg(dir.join("archive.7z"))
        .assert()
        .success();
    let archive = fs::read(dir.join("archive.7z")).unwrap();
    fs::remove_file(dir.join("archive.7z")).unwrap();
    for name in names {
        for (index, chunk) in archive.chunks(archive.len().div_ceil(3)).enumerate() {
            fs::write(dir.join(format!("{name}.{:03}", index + 1)), chunk).unwrap();
        }
    }
}

/// Expected mode for `mode` under the current umask, taken from a new directory
#[cfg(unix)]
pub fn umasked(mode: u32, dir: &Path) -> u32 {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

    let reference = dir.join(format!("umasked-{mode:o}"));
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(mode)
        .create(&reference)
        .unwrap();
    std::fs::metadata(&reference).unwrap().permissions().mode() & 0o777
}

/// Creates files in the specified directory.
///
/// ## Example
///
/// ```no_run
/// let (_dropper, dir) = testdir().unwrap();
/// create_files_in(dir, &["file1.txt", "file2.txt"]);
/// ```
pub fn create_files_in(dir: &Path, files: &[&str]) {
    for f in files {
        std::fs::File::create(dir.join(f)).unwrap();
    }
}

/// Write random content to a file
pub fn write_random_content(file: &mut impl Write, rng: &mut impl RngCore) {
    let mut data = vec![0; rng.random_range(0..8192)];

    rng.fill_bytes(&mut data);
    file.write_all(&data).unwrap();
}

/// Check that two directories have the exact same content recursively.
/// Checks equility of file types if preserve_permissions is true, ignored on non-unix
// Silence clippy warning that triggers because of the `#[cfg(unix)]` on Windows.
#[allow(clippy::only_used_in_recursion)]
pub fn assert_same_directory(x: impl Into<PathBuf>, y: impl Into<PathBuf>, preserve_permissions: bool) {
    fn read_dir(dir: impl Into<PathBuf>) -> impl Iterator<Item = fs::DirEntry> {
        let mut dir: Vec<_> = fs::read_dir(dir).unwrap().map(|entry| entry.unwrap()).collect();
        dir.sort_by_key(|x| x.file_name());
        dir.into_iter()
    }

    let mut x = read_dir(x);
    let mut y = read_dir(y);

    loop {
        match (x.next(), y.next()) {
            (Some(x), Some(y)) => {
                assert_eq!(x.file_name(), y.file_name());

                let meta_x = x.metadata().unwrap();
                let meta_y = y.metadata().unwrap();
                let ft_x = meta_x.file_type();
                let ft_y = meta_y.file_type();

                #[cfg(unix)]
                if preserve_permissions {
                    assert_eq!(ft_x, ft_y);
                }

                if ft_x.is_dir() && ft_y.is_dir() {
                    assert_same_directory(x.path(), y.path(), preserve_permissions);
                } else if (ft_x.is_file() && ft_y.is_file()) || (ft_x.is_symlink() && ft_y.is_symlink()) {
                    assert_eq!(meta_x.len(), meta_y.len());
                    assert_eq!(fs::read(x.path()).unwrap(), fs::read(y.path()).unwrap());
                } else {
                    panic!(
                        "entries should be both directories or both files\n  left: `{:?}`,\n right: `{:?}`",
                        x.path(),
                        y.path()
                    );
                }
            }

            (None, None) => break,

            (x, y) => {
                panic!(
                    "directories don't have the same number of entries\n  left: `{:?}`,\n right: `{:?}`",
                    x.map(|x| x.path()),
                    y.map(|y| y.path()),
                )
            }
        }
    }
}

#[test]
fn src_is_src() {
    assert_same_directory("src", "src", true);
}

#[test]
#[should_panic]
fn src_is_not_tests() {
    assert_same_directory("src", "tests", false);
}
