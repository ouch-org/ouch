//! SevenZip archive format compress function

use std::{
    fmt::Display,
    io::{BufWriter, Read, Seek, Write},
    path::{Path, PathBuf},
};

use bstr::ByteSlice;
use fs_err as fs;
use same_file::Handle;
use sevenz_rust2::ArchiveEntry;

use super::zip::{read_symlink_target, symlink_target_from_bytes};
use crate::{
    QuestionPolicy, Result,
    error::{Error, FinalError},
    info,
    list::{FileInArchive, ListFileType},
    utils::{
        BytesFmt, CreatedDirs, FileVisibilityPolicy, PathFmt, canonical_dest_inside_root, cd_into_same_dir_as,
        copy_limited_decompression_shared, create_symlink, is_same_file_as_output, max_decompressed_bytes,
        resolve_extraction_conflict, validate_dest_inside_root, validate_entry_path, validate_symlink_target,
        warn_skipping_special_file,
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

    let mut entry_extract_fn =
        |entry: &ArchiveEntry, reader: &mut dyn Read, _path: &PathBuf| -> Result<bool, sevenz_rust2::Error> {
            // Manually handle writing all files from 7z archive (the library defaults ignore empty files)

            let name_as_path = Path::new(entry.name());
            let safe_relpath = match validate_entry_path(name_as_path) {
                Ok(p) => p,
                Err(e) => {
                    warning!("skipping unsafe 7z entry {}: {}", PathFmt(name_as_path), e);
                    crate::utils::mark_entry_unextracted();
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
                let symlink_target = match unix_mode(entry).is_some_and(|mode| mode & 0o170000 == 0o120000) {
                    true => Some(symlink_target_from_bytes(&read_symlink_target(&mut *reader)?)),
                    false => None,
                };
                // Checked before an old file is replaced
                if let Some(target) = &symlink_target
                    && validate_symlink_target(&safe_relpath, target).is_err()
                {
                    return skip_symlink(&file_path, "it leads out of the output folder");
                }

                let dest = match resolve_extraction_conflict(&file_path, question_policy) {
                    Ok(Some(dest)) => dest,
                    Ok(None) => return Ok(true),
                    Err(err) => {
                        conflict_error = Some(err);
                        return Ok(false);
                    }
                };

                info!("extracted ({}) {}", BytesFmt(entry.size()), PathFmt(&dest));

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

                if let Some(target) = symlink_target {
                    // Windows and drives like exFAT can refuse links
                    if let Err(err) = create_symlink(&target, &dest) {
                        return skip_symlink(&dest, err);
                    }
                    files_unpacked += 1;
                    return Ok(true);
                }

                #[cfg(unix)]
                let file = {
                    use fs_err::os::unix::fs::OpenOptionsExt;

                    use crate::utils::sanitize_archive_mode;

                    // Only the mode of a regular file is used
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
                dirs.note_refused(ft::set_file_handle_times(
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
                ));
            }

            files_unpacked += 1;
            Ok(true) // Always proceed
        };

    let password = match password {
        Some(password) => sevenz_rust2::Password::from(password.to_str().map_err(|err| Error::InvalidPassword {
            reason: err.to_string(),
        })?),
        None => sevenz_rust2::Password::empty(),
    };
    // The cap limits header and dictionary memory and keeps LZMA2 on one thread that does not buffer whole work units
    let mut archive = sevenz_rust2::ArchiveReader::new_with_memory_limit(reader, password, 4 * 1024 * 1024)?;
    let result = archive.for_each_entries(|entry, reader| {
        let path = output_path.join(entry.name());
        // A folder entry . is the output folder and an old link in the place of an entry is handled like in tar and zip
        if !(entry.is_directory() && path == output_path) && !path.is_symlink() {
            // Refuses unsafe names and links in the path
            sevenz_rust2::safe_join(output_path, entry.name())?;
        }
        entry_extract_fn(entry, reader, &path)
    });

    // Report the prompt failure instead of the library error it caused.
    if let Some(err) = conflict_error {
        return Err(err);
    }
    result?;

    dirs.apply();
    Ok(files_unpacked)
}

/// Leave out a symlink and go on with the next entry
fn skip_symlink(path: &Path, reason: impl Display) -> Result<bool, sevenz_rust2::Error> {
    warning!("skipping symlink {}: {reason}", PathFmt(path));
    crate::utils::mark_entry_unextracted();
    Ok(true)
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
    // A small crafted file can hold a huge header and 1 GiB is enough for millions of entries
    let archive = sevenz_rust2::Archive::read_with_memory_limit(&mut reader, &password, 1024 * 1024)?;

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
) -> Result<W>
where
    W: Write + Seek,
{
    let mut writer = sevenz_rust2::ArchiveWriter::new(writer)?;
    let mut names = std::collections::HashSet::new();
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

    for explicit_path in files {
        let previous_location = cd_into_same_dir_as(explicit_path)?;
        let _cwd_guard = crate::utils::CwdGuard::new(previous_location);

        // Unwrap safety:
        //   paths should be canonicalized by now, and the root directory rejected.
        let filename = explicit_path.file_name().unwrap();

        for entry in file_visibility_policy.workaround_build_walker_or_broken_link_path(explicit_path, filename) {
            let path = &entry?;

            let metadata = match file_visibility_policy.follow_symlinks {
                true => path.metadata()?,
                false => path.symlink_metadata()?,
            };

            // 7z stores files, directories and symlinks only, and opening a fifo blocks, so leave
            // special files out before anything opens the path
            if !metadata.is_file() && !metadata.is_dir() && !metadata.is_symlink() {
                warn_skipping_special_file(path);
                continue;
            }

            // Avoid compressing the output file into itself, this would open the target of a symlink
            if !metadata.is_symlink()
                && let Ok(handle) = output_handle.as_ref()
                && is_same_file_as_output(path, handle)
            {
                warning!("Cannot compress {} into itself, skipping", PathFmt(output_path));
                continue;
            }

            // Only equal entries can have the same name here
            if !names.insert(path.to_path_buf()) {
                continue;
            }

            info!("Compressing {}", PathFmt(path));

            let entry_name = path.to_str().ok_or_else(|| {
                FinalError::with_title("7z requires that all entry names are valid UTF-8")
                    .detail(format!("File {} has a non-UTF-8 name", PathFmt(path)))
            })?;

            if metadata.is_symlink() {
                // 7z uses forward slashes on every platform
                let separator = std::path::MAIN_SEPARATOR_STR;
                let mut entry = ArchiveEntry::new_file(&entry_name.replace(separator, "/"));
                // Like in 7-Zip and bsdtar the mode marks a symlink and the data is its target
                entry.has_windows_attributes = true;
                entry.windows_attributes = 0x20 | 0x8000 | (0o120777 << 16);
                let target = path.read_link()?.as_os_str().as_encoded_bytes().replace(separator, "/");
                writer.push_archive_entry(entry, Some(target.as_slice()))?;
                continue;
            }

            let entry = ArchiveEntry::from_path(path, entry_name.to_owned());
            let entry_data = match metadata.is_dir() {
                true => None,
                false => Some(fs::File::open(path)?),
            };

            use std::io::{BufRead, BufReader};
            // The library takes an entry without data without a reader and stores no data stream for it
            let entry_data = match entry_data.map(BufReader::new) {
                Some(mut data) => (!data.fill_buf()?.is_empty()).then_some(data),
                None => None,
            };
            writer.push_archive_entry(entry, entry_data)?;
        }
    }

    let bytes = writer.finish()?;
    Ok(bytes)
}
