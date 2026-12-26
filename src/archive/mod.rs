use std::path::Path;

use crate::{Error, FinalError, utils::PathFmt};

#[cfg(feature = "unrar")]
pub mod rar;
pub mod sevenz;
pub mod tar;
pub mod zip;

// Keep the underlying error and its hints, including permission and sandbox diagnostics.
fn entry_error(path: &Path, output_path: &Path, err: impl Into<Error>) -> FinalError {
    FinalError::from(err.into()).detail(format!("Could not add {} to {}", PathFmt(path), PathFmt(output_path)))
}

#[cfg(test)]
mod tests {
    use std::{io::Cursor, path::Path};

    use super::{tar, zip};

    // A fixed-size empty buffer fails on the first write of the entry header.
    #[test]
    fn tar_archive_write_errors_name_the_entry_and_output() {
        let files = [std::env::current_dir().unwrap().join("Cargo.toml")];
        let output = Path::new("output.tar");
        let err = tar::build_archive(&files, output, Cursor::new(&mut [][..]), Default::default(), false).unwrap_err();

        let message = err.to_string();
        assert!(message.contains("Cargo.toml"), "{message}");
        assert!(message.contains("output.tar"), "{message}");
    }

    #[test]
    fn zip_archive_write_errors_name_the_entry_and_output() {
        let file = std::env::current_dir().unwrap().join("Cargo.toml");
        let files = [file.clone(), file];
        let output = Path::new("output.zip");
        let writer = Cursor::new(Vec::new());
        let err = zip::build_archive(&files, output, writer, Default::default(), false, None).unwrap_err();

        let message = err.to_string();
        assert!(message.contains("Duplicate filename"), "{message}");
        assert!(message.contains("Cargo.toml"), "{message}");
        assert!(message.contains("output.zip"), "{message}");
    }
}
