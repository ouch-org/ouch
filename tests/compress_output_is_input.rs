mod utils;

use fs_err as fs;

// compressing onto one of the inputs must not overwrite it
#[test]
fn compress_output_is_input_keeps_file() {
    let (_tempdir, dir) = crate::utils::testdir().unwrap();

    fs::write(dir.join("in.tar"), "precious").unwrap();

    crate::utils::cargo_bin()
        .current_dir(dir)
        .args(["compress", "--yes", "in.tar", "in.tar"])
        .assert()
        .failure()
        .code(1);

    assert_eq!(fs::read_to_string(dir.join("in.tar")).unwrap(), "precious");
}
