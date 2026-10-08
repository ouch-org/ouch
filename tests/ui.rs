/// Snapshot tests for Ouch's output.
///
/// See CONTRIBUTING.md for a brief guide on how to use [`insta`] for these tests.
/// [`insta`]: https://docs.rs/insta
#[macro_use]
mod utils;

use std::{ffi::OsStr, path::Path, process::Output};

use insta::Settings;
use regex::Regex;

use crate::utils::{create_files_in, testdir};

macro_rules! ui {
    ($($t:tt)*) => {
        insta_filter_settings().bind(|| {
            insta::assert_snapshot!($($t)*);
        })
    };
}

fn run_ouch(argv: &str, dir: &Path) -> String {
    run_ouch_with_stdin(argv, dir, None)
}

fn run_ouch_with_stdin(argv: &str, dir: &Path, stdin: Option<&str>) -> String {
    let mut command = utils::cargo_bin();

    if let Some(stdin) = stdin {
        command.write_stdin(stdin);
    }

    let output = command
        .args(argv.split_whitespace().skip(1))
        .current_dir(dir)
        .output()
        .unwrap_or_else(|err| {
            panic!(
                "Failed to run command\n\
                 argv: {argv}\n\
                 path: {dir:?}\n\
                 err: {err}"
            )
        });

    redact_paths(&output_to_string(output), dir)
}

/// Remove random tempdir paths from snapshots to make them deterministic.
fn redact_paths(text: &str, dir: &Path) -> String {
    let dir_name = dir.file_name().and_then(OsStr::to_str).unwrap();

    // this regex should be good as long as the path does not contain whitespace characters
    // Use [^\s"]* instead of \S* to avoid matching quote characters
    let slashes = r"(/|\\(\\)?)";
    let re = Regex::new(&format!(r#"[^\s"]*{slashes}{dir_name}{slashes}"#)).unwrap();
    re.replace_all(text, "<TMP_DIR>/").into()
}

fn output_to_string(output: Output) -> String {
    String::from_utf8(output.stdout).unwrap() + std::str::from_utf8(&output.stderr).unwrap()
}

/// Filter necessary for redactions/transformations, so the snapshot matches even
/// if the output has some randomness
fn insta_filter_settings() -> insta::Settings {
    let mut settings = Settings::new();
    // Sizes can change slightly between runs.
    settings.add_filter(r"\s+\b[[:xdigit:]]+\.[[:xdigit:]]+ (  |ki|Mi|Gi|Ti)B\b", " [SIZE]");
    // .exe shows up for Windows but not for Linux
    settings.add_filter(r"(Usage:.*\b)ouch(\.exe)?\b", "${1}[OUCH_BIN]");
    // Windows paths use `\` instead of `/`
    settings.add_filter(r"\\", "/");
    // Normalise OS-specific io::Error text in fs-err messages
    settings.add_filter(r": [^\n]*\(os error \d+\)", ": [OS_ERROR]");
    // Some CI targets cannot enable Landlock; it is unrelated to the UI assertions.
    settings.add_filter(
        r"(?m)^\[WARNING\] Sandbox: could not enable Landlock; running without a sandbox\. This requires the Landlock LSM to be enabled and a kernel with ABI v6 \(Linux 6\.12 or newer\)\r?\n?",
        "",
    );
    settings
}

#[test]
fn ui_test_err_compress_missing_extension() {
    let (_dropper, dir) = testdir().unwrap();

    // prepare
    create_files_in(dir, &["input"]);

    ui!(run_ouch("ouch compress input output", dir));
}

#[test]
fn ui_test_err_decompress_missing_extension() {
    let (_dropper, dir) = testdir().unwrap();

    create_files_in(dir, &["a", "b.unknown"]);

    let snapshot = concat_snapshot_filename_rar_feature("ui_test_err_decompress_missing_extension");
    ui!(format!("{snapshot}-1"), run_ouch("ouch decompress a", dir));
    ui!(format!("{snapshot}-2"), run_ouch("ouch decompress a b.unknown", dir));
    ui!(format!("{snapshot}-3"), run_ouch("ouch decompress b.unknown", dir));
}

#[test]
fn ui_test_err_missing_files() {
    let (_dropper, dir) = testdir().unwrap();

    ui!(run_ouch("ouch compress a b", dir));
    ui!(run_ouch("ouch decompress a b", dir));
    ui!(run_ouch("ouch list a b", dir));
}

#[test]
fn ui_test_err_format_flag() {
    let (_dropper, dir) = testdir().unwrap();

    // prepare
    create_files_in(dir, &["input"]);

    let snapshot = concat_snapshot_filename_rar_feature("ui_test_err_format_flag");
    ui!(
        format!("{snapshot}-1"),
        run_ouch("ouch compress input output --format tar.gz.unknown", dir),
    );
    ui!(
        format!("{snapshot}-2"),
        run_ouch("ouch compress input output --format targz", dir),
    );
    ui!(
        format!("{snapshot}-3"),
        run_ouch("ouch compress input output --format .tar.$#!@.rest", dir),
    );
}

#[test]
fn ui_test_ok_format_flag() {
    let (_dropper, dir) = testdir().unwrap();

    // prepare
    create_files_in(dir, &["input"]);

    ui!(run_ouch("ouch compress input output1 --format tar.gz", dir));
    ui!(run_ouch("ouch compress input output2 --format .tar.gz", dir));
}

#[test]
fn ui_test_ok_compress() {
    let (_dropper, dir) = testdir().unwrap();

    // prepare
    create_files_in(dir, &["input"]);

    ui!(run_ouch("ouch compress input output.zip", dir));
    ui!(run_ouch("ouch compress input output.gz", dir));
}

#[test]
fn ui_test_ok_decompress() {
    let (_dropper, dir) = testdir().unwrap();

    // prepare
    create_files_in(dir, &["input"]);
    run_ouch("ouch compress input output.zst", dir);

    ui!(run_ouch("ouch decompress output.zst", dir));
}

#[test]
fn ui_test_ok_decompress_multiple_files() {
    let (_dropper, dir) = testdir().unwrap();

    let inputs_dir = dir.join("input");
    std::fs::create_dir(&inputs_dir).unwrap();

    let output_dir = dir.join("output");
    std::fs::create_dir(&output_dir).unwrap();

    // prepare
    create_files_in(&inputs_dir, &["input", "input2", "input3"]);

    let compress_command = format!("ouch compress {} output.tar.zst", inputs_dir.display());
    run_ouch(&compress_command, dir);

    let decompress_command = format!("ouch decompress output.tar.zst --dir {}", output_dir.display());

    let stdout = run_ouch(&decompress_command, dir);

    let mut lines: Vec<_> = stdout.lines().collect();
    lines.sort();
    ui!(lines.join("\n"));
}

#[test]
fn ui_test_usage_help_flag() {
    ui!(output_to_string(ouch!("--help")));
    ui!(output_to_string(ouch!("-h")));
}

/// Concatenates `with_rar` or `without_rar` if the feature is toggled or not.
fn concat_snapshot_filename_rar_feature(name: &str) -> String {
    let suffix = if cfg!(feature = "unrar") {
        "with_rar"
    } else {
        "without_rar"
    };

    format!("{name}_{suffix}")
}

#[test]
fn ui_test_decompress_with_unknown_extension_shows_output_path() {
    let (_dropper, dir) = testdir().unwrap();

    create_files_in(dir, &["input.txt"]);

    // Compress with zst
    run_ouch("ouch compress input.txt compressed.zst", dir);

    // Rename to unknown extension
    std::fs::rename(dir.join("compressed.zst"), dir.join("file.unknown")).unwrap();

    std::fs::create_dir(dir.join("output")).unwrap();

    // Decompress with stdin input to confirm format detection
    let output = utils::cargo_bin()
        .args(["decompress", "file.unknown", "--dir", "output"])
        .current_dir(dir)
        .write_stdin("y\n")
        .output()
        .unwrap();

    ui!(redact_paths(&output_to_string(output), dir));
}

#[test]
fn ui_test_err_decompress_output_file_exists() {
    let (_dropper, dir) = testdir().unwrap();

    // Create a file "out" that will conflict with decompression output
    create_files_in(dir, &["input", "out"]);

    run_ouch("ouch compress input out.gz", dir);

    // Try to decompress out.gz, which would extract to "out" (already exists)
    // Answer "s" (skip) to the conflict prompt
    ui!(run_ouch_with_stdin("ouch decompress out.gz", dir, Some("s\n")));
}

#[test]
fn ui_test_err_decompress_split_7z_missing_volume() {
    let (_dropper, dir) = testdir().unwrap();

    utils::create_split_7z(dir, &["archive.7z"]);
    std::fs::remove_file(dir.join("archive.7z.002")).unwrap();

    ui!(run_ouch("ouch decompress archive.7z.001 archive.7z.003", dir));
}

#[test]
fn ui_test_ok_decompress_directory_created_message_is_uniform_across_formats() {
    let (_dropper, dir) = testdir().unwrap();

    //prepare
    let empty_dir = dir.join("empty");
    std::fs::create_dir(&empty_dir).unwrap();
    create_files_in(dir, &["input.txt"]);

    for archive in ["output.zip", "output.tar.gz", "output.7z"] {
        run_ouch(&format!("ouch compress empty input.txt {archive}"), dir);

        let output = run_ouch(&format!("ouch decompress {archive} --yes"), dir);
        assert!(
            output.contains("Directory \"output/empty\" created")
                || output.contains("Directory \"output\\empty\" created"),
            "decompressing {archive} should report the created directory like the other formats, got:\n{output}"
        );
    }
}

#[test]
fn ui_test_err_decompress_tar_with_leftover_gzip_layer() {
    // Regression test for https://github.com/ouch-org/ouch/issues/882:
    // a file like `archive.tar.gz.gz` that got misnamed `archive.tgz` only has its
    // outer gzip layer stripped by the `.tgz` extension, leaving the tar parser to
    // choke on what is still gzip-compressed data. That used to surface as a raw,
    // confusing `tar` crate error (e.g. "numeric field did not have utf-8 text").
    let (_dropper, dir) = testdir().unwrap();

    create_files_in(dir, &["input.txt"]);

    // Build `archive.tar.gz.gz`: a tar archive, gzip-compressed twice.
    run_ouch("ouch compress input.txt archive.tar.gz", dir);
    run_ouch("ouch compress archive.tar.gz archive.tar.gz.gz", dir);
    std::fs::remove_file(dir.join("archive.tar.gz")).unwrap();

    // Misname it as `.tgz`, so only one gzip layer gets stripped before the tar parser runs.
    std::fs::rename(dir.join("archive.tar.gz.gz"), dir.join("archive.tgz")).unwrap();

    ui!(run_ouch("ouch decompress archive.tgz", dir));
}

#[test]
fn test_decompress_tar_with_entry_name_colliding_with_compression_magic() {
    // A valid tar archive whose first entry's filename happens to start with the same bytes
    // as a compression format's magic number (bzip2's is "BZh") must still extract correctly:
    // the leftover-compression check that ui_test_err_decompress_tar_with_leftover_gzip_layer
    // exercises above must only fire once tar parsing has genuinely failed, not just because
    // the raw start of a valid tar stream happens to collide with a magic sequence.
    let (_dropper, dir) = testdir().unwrap();

    create_files_in(dir, &["BZh-notes.txt"]);
    std::fs::write(
        dir.join("BZh-notes.txt"),
        b"not actually bzip2, just a filename that starts like it",
    )
    .unwrap();

    run_ouch("ouch compress BZh-notes.txt archive.tar", dir);

    std::fs::create_dir(dir.join("output")).unwrap();
    let output = run_ouch("ouch decompress archive.tar --dir output", dir);
    assert!(
        !output.to_lowercase().contains("error"),
        "extraction should succeed, got: {output}"
    );

    let extracted = std::fs::read_to_string(dir.join("output").join("BZh-notes.txt")).unwrap();
    assert_eq!(extracted, "not actually bzip2, just a filename that starts like it");
}
