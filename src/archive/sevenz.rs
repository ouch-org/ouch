//! SevenZip archive format compress function

use std::{
    io::{BufWriter, ErrorKind, Read, Seek, Write},
    path::{Path, PathBuf},
};

use bstr::ByteSlice;
use fs_err as fs;
use same_file::Handle;
use sevenz_rust2::ArchiveEntry;

use crate::{
    QuestionPolicy, Result,
    error::{Error, FinalError},
    info,
    list::{FileInArchive, ListFileType},
    utils::{
        BytesFmt, CreatedDirs, FileVisibilityPolicy, PathFmt, canonical_dest_inside_root, cd_into_same_dir_as,
        copy_limited_decompression_shared, is_same_file_as_output, max_decompressed_bytes, resolve_extraction_conflict,
        validate_dest_inside_root, validate_entry_path, warn_skipping_special_file,
    },
    warning,
};

pub fn unpack_archive<R>(
    reader: R,
    output_path: &Path,
    password: Option<&[u8]>,
    question_policy: QuestionPolicy,
) -> Result<u64>
where
    R: Read + Seek,
{
    let mut files_unpacked = 0;
    // The closure cannot return an ouch error so it is carried out here.
    let mut conflict_error = None;
    // The limit counts the output of all entries together
    let mut remaining = max_decompressed_bytes();
    let mut dirs = CreatedDirs::new(output_path);

    let entry_extract_fn =
        |entry: &ArchiveEntry, reader: &mut dyn Read, _path: &PathBuf| -> Result<bool, sevenz_rust2::Error> {
            // Manually handle writing all files from 7z archive (the library defaults ignore empty files)

            let name_as_path = Path::new(entry.name());
            let safe_relpath = match validate_entry_path(name_as_path) {
                Ok(p) => p,
                Err(e) => {
                    warning!("skipping unsafe 7z entry {}: {}", PathFmt(name_as_path), e);
                    return Ok(true);
                }
            };
            let file_path = output_path.join(&safe_relpath);

            if let Err(e) = validate_dest_inside_root(output_path, &file_path) {
                warning!("skipping 7z entry {}: {}", PathFmt(&file_path), e);
                crate::utils::mark_entry_unextracted();
                return Ok(true);
            }

            if entry.is_directory() {
                info!("Directory {} created", PathFmt(&file_path));
                let mtime = entry.has_last_modified_date.then(|| entry.last_modified_date().into());
                let mode = unix_mode(entry).filter(|mode| mode & 0o170000 == 0o040000);
                if let Err(err) = dirs.create(&file_path, mode, mtime) {
                    conflict_error = Some(err);
                    return Ok(false);
                }
            } else {
                let dest = match resolve_extraction_conflict(&file_path, question_policy) {
                    Ok(Some(dest)) => dest,
                    Ok(None) => return Ok(true),
                    Err(err) => {
                        conflict_error = Some(err);
                        return Ok(false);
                    }
                };

                info!("extracted ({}) {}", BytesFmt(entry.size()), PathFmt(&dest));
                if unix_mode(entry).is_some_and(|mode| mode & 0o170000 == 0o120000) {
                    warning!(
                        "extracting symlink {} as a text file: ouch cannot restore symlinks from 7z",
                        PathFmt(&dest)
                    );
                }

                if let Err(err) = dirs.create(dest.parent().unwrap_or(output_path), None, None) {
                    conflict_error = Some(err);
                    return Ok(false);
                }

                let dest = match canonical_dest_inside_root(output_path, &dest) {
                    Ok(dest) => dest,
                    Err(err) => {
                        conflict_error = Some(err);
                        return Ok(false);
                    }
                };

                #[cfg(unix)]
                let file = {
                    use fs_err::os::unix::fs::OpenOptionsExt;

                    use crate::utils::sanitize_archive_mode;

                    // A symlink stored by 7-Zip is written as a plain file and keeps the default mode
                    let mode = unix_mode(entry).filter(|mode| mode & 0o170000 == 0o100000);
                    fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .mode(mode.map_or(0o666, sanitize_archive_mode))
                        .open(&dest)?
                };
                #[cfg(not(unix))]
                let file = fs::OpenOptions::new().write(true).create_new(true).open(&dest)?;
                let mut writer = BufWriter::new(file);
                copy_limited_decompression_shared(reader, &mut writer, &mut remaining)?;

                use filetime_creation as ft;
                // Surface mtime-set failures as warnings so users know timestamps weren't preserved
                if let Err(e) = ft::set_file_handle_times(
                    writer.get_ref().file(),
                    // A time the archive does not store is left unchanged
                    entry
                        .has_access_date
                        .then(|| ft::FileTime::from_system_time(entry.access_date().into())),
                    entry
                        .has_last_modified_date
                        .then(|| ft::FileTime::from_system_time(entry.last_modified_date().into())),
                    entry
                        .has_creation_date
                        .then(|| ft::FileTime::from_system_time(entry.creation_date().into())),
                ) {
                    warning!("could not set timestamps on {}: {e}", PathFmt(&dest));
                }
            }

            files_unpacked += 1;
            Ok(true) // Always proceed
        };

    // The cap limits header and dictionary memory and keeps LZMA2 on one thread that does not buffer whole work units
    let limits = sevenz_rust2::ExtractLimits::new().max_memory_kb(4 * 1024 * 1024);
    let result = match password {
        Some(password) => sevenz_rust2::decompress_with_extract_fn_password_and_limits(
            reader,
            output_path,
            sevenz_rust2::Password::from(password.to_str().map_err(|err| Error::InvalidPassword {
                reason: err.to_string(),
            })?),
            limits,
            entry_extract_fn,
        ),
        None => sevenz_rust2::decompress_with_extract_fn_and_limits(reader, output_path, limits, entry_extract_fn),
    };

    // Report the prompt failure instead of the library error it caused.
    if let Some(err) = conflict_error {
        return Err(err);
    }
    result?;

    dirs.apply()?;
    Ok(files_unpacked)
}

/// Unix mode that 7-Zip keeps in the high bits of the attributes
fn unix_mode(entry: &ArchiveEntry) -> Option<u32> {
    let attributes = entry.windows_attributes;
    (entry.has_windows_attributes && attributes & 0x8000 != 0).then_some(attributes >> 16)
}

/// List contents of `archive_path`, returning a vector of archive entries
pub fn list_archive<R>(mut reader: R, password: Option<&[u8]>) -> Result<impl Iterator<Item = Result<FileInArchive>>>
where
    R: Read + Seek,
{
    let password = match password {
        Some(password) => sevenz_rust2::Password::from(password.to_str().map_err(|err| Error::InvalidPassword {
            reason: err.to_string(),
        })?),
        None => sevenz_rust2::Password::empty(),
    };
    // The headers hold every entry so nothing is decompressed or written
    let archive = sevenz_rust2::Archive::read(&mut reader, &password)?;

    let files = archive.files.into_iter().map(|entry| {
        Ok(FileInArchive {
            path: entry.name().into(),
            file_type: if entry.is_directory() {
                ListFileType::Directory
            } else {
                ListFileType::File
            },
            size: Some(entry.size()),
        })
    });
    Ok(files.collect::<Vec<_>>().into_iter())
}

pub fn build_archive<W>(
    files: &[PathBuf],
    output_path: &Path,
    writer: W,
    file_visibility_policy: FileVisibilityPolicy,
    password: Option<&[u8]>,
    sandbox_active: bool,
) -> Result<W>
where
    W: Write + Seek,
{
    let mut writer = sevenz_rust2::ArchiveWriter::new(writer)?;
    if let Some(password) = password {
        let password = password.to_str().map_err(|err| Error::InvalidPassword {
            reason: err.to_string(),
        })?;
        // The header with the file names is encrypted too
        writer.set_content_methods(vec![
            sevenz_rust2::encoder_options::AesEncoderOptions::new(password.into()).into(),
            sevenz_rust2::EncoderMethod::LZMA2.into(),
        ]);
    }
    let output_handle = Handle::from_path(output_path);

    for filename in files {
        let previous_location = cd_into_same_dir_as(filename)?;
        let _cwd_guard = crate::utils::CwdGuard::new(previous_location);

        // Unwrap safety:
        //   paths should be canonicalized by now, and the root directory rejected.
        let filename = filename.file_name().unwrap();

        for entry in file_visibility_policy.build_walker(filename) {
            let entry = entry?;
            let path = entry.path();

            // use metadata instead of symlink_metadata, 7z doesn't support symlinks
            let metadata = match path.metadata() {
                Ok(metadata) => metadata,
                Err(err) if path.is_symlink() => {
                    warning!("skipping broken symlink {}: {err}", PathFmt(path));
                    continue;
                }
                Err(err) => return Err(err.into()),
            };

            // 7z stores files and directories only, and opening a fifo blocks, so leave
            // special files out before anything opens the path
            if !metadata.is_file() && !metadata.is_dir() {
                warn_skipping_special_file(path);
                continue;
            }

            // The walker only descends into a symlink given as an argument, any other would become an
            // empty directory
            if metadata.is_dir()
                && entry.depth() > 0
                && entry.path_is_symlink()
                && !file_visibility_policy.follow_symlinks
            {
                warning!(
                    "skipping symlink {}: ouch cannot store symlinks to directories in 7z, use --follow-symlinks to store the contents",
                    PathFmt(path)
                );
                continue;
            }

            // Avoid compressing the output file into itself
            if let Ok(handle) = output_handle.as_ref()
                && is_same_file_as_output(path, handle)
            {
                warning!("Cannot compress {} into itself, skipping", PathFmt(output_path));
                continue;
            }

            info!("Compressing {}", PathFmt(path));

            let entry_name = path.to_str().ok_or_else(|| {
                FinalError::with_title("7z requires that all entry names are valid UTF-8")
                    .detail(format!("File {} has a non-UTF-8 name", PathFmt(path)))
            })?;

            let entry = sevenz_rust2::ArchiveEntry::from_path(path, entry_name.to_owned());
            let entry_data = if metadata.is_dir() {
                None
            } else {
                match fs::File::open(path) {
                    Ok(file) => Some(file),
                    // The sandbox only allows reading the input and refuses link targets outside it
                    Err(err) if sandbox_active && err.kind() == ErrorKind::PermissionDenied && path.is_symlink() => {
                        warning!(
                            "skipping symlink {}: its target cannot be read inside the sandbox, use --follow-symlinks to read it without the sandbox",
                            PathFmt(path)
                        );
                        continue;
                    }
                    Err(err) => return Err(err.into()),
                }
            };

            writer.push_archive_entry::<fs::File>(entry, entry_data)?;
        }
    }

    let bytes = writer.finish()?;
    Ok(bytes)
}
