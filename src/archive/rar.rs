//! Contains RAR-specific building and unpacking functions

use std::path::{Path, PathBuf};

use fs_err as fs;
use unrar::{
    Archive, ExtractEvent,
    error::{Code, UnrarError, When},
};

use crate::{
    QuestionPolicy,
    error::{Error, FinalError, Result},
    info,
    list::{FileInArchive, ListFileType},
    utils::{
        BytesFmt, CreatedDirs, PathFmt, canonical_dest_inside_root, resolve_extraction_conflict, set_permission_mode,
        validate_dest_inside_root, validate_entry_path,
    },
    warning,
};

/// Unpacks the archive into `output_folder` and asks before replacing files.
pub fn unpack_archive(
    archive_path: &Path,
    output_folder: &Path,
    password: Option<&[u8]>,
    question_policy: QuestionPolicy,
) -> Result<u64> {
    // Rar reference records need a full extraction pass to resolve.
    fs::create_dir_all(output_folder)?;
    let staging = tempfile::Builder::new()
        .prefix(".ouch-tmp-")
        .tempdir_in(output_folder)?;
    let mut dirs = CreatedDirs::new(output_folder);
    // Other users must not reach the files unrar first writes with the default mode
    dirs.note_refused(set_permission_mode(staging.path(), 0o700));
    // OUCH_MAX_DECOMPRESSED_BYTES does not limit RAR entries because UnRAR writes them itself
    let result = extract_all(archive_path, staging.path(), password);
    // The good files of a damaged archive are moved before the error is returned
    let files_unpacked = move_into_place(
        staging.path(),
        staging.path(),
        output_folder,
        &mut dirs,
        question_policy,
    )?;
    dirs.apply();
    result?;
    Ok(files_unpacked)
}

/// Move each staged entry into `output_folder` at the same relative path.
fn move_into_place(
    root: &Path,
    dir: &Path,
    output_folder: &Path,
    dirs: &mut CreatedDirs,
    question_policy: QuestionPolicy,
) -> Result<u64> {
    let mut files_unpacked = 0;
    for entry in fs::read_dir(dir)? {
        let source = entry?.path();
        let dest = output_folder.join(source.strip_prefix(root).expect("child of staging root"));

        validate_dest_inside_root(output_folder, &dest)?;

        let metadata = fs::symlink_metadata(&source)?;
        if metadata.is_dir() {
            #[cfg(unix)]
            let mode = Some(std::os::unix::fs::PermissionsExt::mode(&metadata.permissions()));
            #[cfg(not(unix))]
            let mode = None;
            dirs.create(&dest, mode, metadata.modified().ok())?;
            info!("Directory {} created", PathFmt(&dest));
            // unrar set the stored mode and entries cannot be moved out of a read-only folder
            dirs.note_refused(set_permission_mode(&source, 0o700));
            files_unpacked += 1 + move_into_place(root, &source, output_folder, dirs, question_policy)?;
        } else if let Some(target) = resolve_extraction_conflict(&dest, question_policy)? {
            let target = canonical_dest_inside_root(output_folder, &target)?;
            // unrar sets the stored mode with special bits and without the umask
            #[cfg(unix)]
            if metadata.is_file() {
                use std::os::unix::fs::PermissionsExt;

                use crate::utils::sanitize_archive_mode;

                let mode = sanitize_archive_mode(metadata.permissions().mode()) & !*crate::UMASK;
                dirs.note_refused(set_permission_mode(&source, mode));
            }
            let size = metadata.len();
            fs::rename(&source, &target)?;
            info!("extracted ({}) {}", BytesFmt(size), PathFmt(&target));
            files_unpacked += 1;
        }
    }
    Ok(files_unpacked)
}

/// Extract the whole archive into a staging folder in one pass.
fn extract_all(archive_path: &Path, output_folder: &Path, password: Option<&[u8]>) -> Result<()> {
    let archive = match password {
        Some(password) => Archive::with_password(archive_path, password),
        None => Archive::new(archive_path),
    };

    let archive = archive.open_for_processing()?;

    let mut first_err: Option<(PathBuf, i32)> = None;
    let mut failed_entry = None;
    let mut unsafe_path: Option<(PathBuf, String)> = None;

    let cb_result = archive.extract_all_with_callback(output_folder, |event| match event {
        ExtractEvent::Start { filename, .. } => {
            if let Err(e) = validate_entry_path(&filename) {
                warning!("refusing unsafe rar entry {}: {}", PathFmt(&filename), e);
                unsafe_path = Some((filename, e.to_string()));
                false
            } else {
                true
            }
        }
        // Workaround because unrar reports Ok for a damaged entry too but removes its file
        ExtractEvent::Ok { filename, .. } => {
            if failed_entry.is_none() && fs::symlink_metadata(output_folder.join(&filename)).is_err() {
                failed_entry = Some(filename);
            }
            true
        }
        ExtractEvent::Err { filename, error_code } => {
            first_err = Some((filename, error_code));
            // Returning false cancels the rest of the extraction so any
            // additional per-file errors don't get silently swallowed.
            false
        }
        ExtractEvent::LargeDictWarning {
            dict_size_kb,
            max_dict_size_kb,
        } => {
            info!(
                "archive requires {} KiB dictionary; this build supports up to {} KiB",
                dict_size_kb, max_dict_size_kb,
            );
            // Reject the oversized dictionary so the DLL fails the
            // operation with Code::LargeDict instead of silently
            // proceeding with a result it cannot actually produce.
            false
        }
        _ => true,
    });

    if let Some((path, reason)) = unsafe_path {
        return Err(Error::Custom {
            reason: FinalError::with_title(format!("refusing to extract unsafe rar entry {}", PathFmt(&path)))
                .detail(reason),
        });
    }

    if let Some((path, code)) = first_err {
        let inner = UnrarError::from(Code::from(code), When::Process).to_string();
        return Err(Error::Custom {
            reason: FinalError::with_title(format!("failed to extract {}", PathFmt(&path))).detail(inner),
        });
    }
    if let (Err(err), Some(path)) = (&cb_result, failed_entry) {
        return Err(Error::Custom {
            reason: FinalError::with_title(format!("failed to extract {}", PathFmt(&path))).detail(err.to_string()),
        });
    }
    let _status = cb_result?;
    Ok(())
}

/// List contents of `archive_path`, returning a vector of archive entries
pub fn list_archive(
    archive_path: &Path,
    password: Option<&[u8]>,
) -> Result<impl Iterator<Item = Result<FileInArchive>> + use<>> {
    let archive = match password {
        Some(password) => Archive::with_password(archive_path, password),
        None => Archive::new(archive_path),
    };

    Ok(archive.open_for_listing()?.map(|item| {
        let item = item?;
        let is_dir = item.is_directory();
        let size = Some(item.unpacked_size);
        let path = item.filename;

        Ok(FileInArchive {
            path,
            file_type: if is_dir {
                ListFileType::Directory
            } else {
                ListFileType::File
            },
            size,
        })
    }))
}

pub fn no_compression() -> Error {
    Error::UnsupportedFormat {
        reason: "Creating RAR archives is not allowed due to licensing restrictions.".into(),
    }
}
