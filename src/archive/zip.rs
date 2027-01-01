//! Contains Zip-specific building and unpacking functions

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::{
    collections::HashSet,
    io::{self, prelude::*},
    path::{Path, PathBuf},
    time::SystemTime,
};

use fs_err as fs;
use is_executable::is_executable;
use same_file::Handle;
use time::{OffsetDateTime, PrimitiveDateTime, UtcOffset};
use zip::{self, DateTime, ZipArchive, read::ZipFile};

use crate::{
    QuestionPolicy, Result,
    error::FinalError,
    info, info_accessible,
    list::{FileInArchive, ListFileType},
    utils::{
        BytesFmt, CreatedDirs, FileType, FileVisibilityPolicy, PathFmt, canonical_dest_inside_root, canonicalize,
        cd_into_same_dir_as, copy_limited_decompression_shared, create_symlink, get_invalid_utf8_paths,
        is_same_file_as_output, max_decompressed_bytes, pretty_format_list_of_paths, read_file_type,
        resolve_extraction_conflict, sanitize_archive_mode, skip_link, validate_dest_inside_root,
        validate_symlink_target, warn_skipping_special_file,
    },
    warning,
};

// The zip crate treats backslashes as separators even for files written on Unix.
fn entry_path<R: Read>(file: &ZipFile<'_, R>) -> Option<PathBuf> {
    let enclosed = file.enclosed_name()?;
    if cfg!(unix) && file.system() == zip::System::Unix && file.name_raw().contains(&b'\\') {
        let name = file.name().ok()?;
        let path = Path::new(name.as_ref());
        if path
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)))
        {
            return Some(path.to_owned());
        }
    }
    Some(enclosed)
}

/// Unpacks the archive given by `archive` into the folder given by `output_folder`.
/// Assumes that output_folder is empty
pub fn unpack_archive<R>(
    reader: R,
    output_folder: &Path,
    password: Option<&[u8]>,
    question_policy: QuestionPolicy,
) -> Result<u64>
where
    R: Read + Seek,
{
    let mut files_unpacked = 0;
    let mut archive = ZipArchive::new(reader)?;
    // The limit counts the output of all entries together
    let mut remaining = max_decompressed_bytes();
    let mut dirs = CreatedDirs::new(output_folder);

    for idx in 0..archive.len() {
        let mut file = match password {
            Some(password) => archive.by_index_decrypt(idx, password)?,
            None => archive.by_index(idx)?,
        };
        let relpath = match entry_path(&file) {
            Some(path) => path,
            None => {
                let name = file.name().unwrap_or_else(|_| String::from_utf8_lossy(file.name_raw()));
                warning!("skipping entry {} with unsafe name: {}", idx, name);
                crate::utils::mark_entry_unextracted();
                continue;
            }
        };

        let file_path = output_folder.join(&relpath);

        validate_dest_inside_root(output_folder, &file_path)?;

        display_zip_comment_if_exists(&file);

        let mode = file.unix_mode();
        let is_dir = file.name()?.ends_with('/');

        if mode.is_some_and(|mode| mode & 0o170000 == 0o120000) {
            // Symlink targets are arbitrary bytes on Unix, not guaranteed UTF-8; read as bytes.
            let target_bytes = read_symlink_target(&mut file)?;
            let target = symlink_target_from_bytes(&target_bytes);

            if validate_symlink_target(&relpath, &target).is_err() {
                skip_link(&file_path, &target, "it leads out of the output folder");
                continue;
            }
            #[cfg(unix)]
            let make_link = create_symlink;
            #[cfg(windows)]
            let make_link = |target: &Path, link: &Path| match is_dir {
                true => std::os::windows::fs::symlink_dir(target, link),
                false => create_symlink(target, link),
            };
            let Some(link) = dirs.place_link(&file_path, &target, question_policy, make_link)? else {
                continue;
            };
            info!("linking {} -> \"{}\"", PathFmt(&link), target.display());
            files_unpacked += 1;
            continue;
        }

        match is_dir {
            _is_dir @ true => {
                info!("Directory {} created", PathFmt(&file_path));

                // Only a Unix mode is used because a DOS read-only flag does not protect a folder
                let mode = mode.filter(|_| file.system() == zip::System::Unix);
                // Like in bsdtar a mode without a file type gets the execute bits that a folder needs
                let execute = mode.map_or(0, |mode| if mode & 0o170000 == 0 { 0o111 } else { 0 });
                let mode = mode.and_then(valid_unix_permissions).map(|mode| mode | execute);
                dirs.create(&file_path, mode, modified_time(&file))?;
            }
            _is_file @ false => {
                dirs.create(file_path.parent().unwrap_or(output_folder), None, None)?;

                let Some(resolved) = resolve_extraction_conflict(&file_path, question_policy)? else {
                    continue;
                };
                let resolved = canonical_dest_inside_root(output_folder, &resolved)?;
                let file_path = resolved.as_path();

                #[cfg(unix)]
                let mut output_file = {
                    use fs_err::os::unix::fs::OpenOptionsExt;
                    let mode = mode.and_then(valid_unix_permissions).unwrap_or(0o644);
                    fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .mode(mode)
                        .open(file_path)?
                };
                #[cfg(not(unix))]
                let mut output_file = fs::OpenOptions::new().write(true).create_new(true).open(file_path)?;
                {
                    copy_limited_decompression_shared(&mut file, &mut output_file, &mut remaining)?;
                }
                dirs.note_refused(set_last_modified_time(&file, &output_file));
                #[cfg(unix)]
                dirs.note_refused(unix_set_permissions(file_path, &file));

                // same reason is in _is_dir: long, often not needed text
                info!("extracted ({}) {}", BytesFmt(file.size()), PathFmt(file_path));
            }
        }

        files_unpacked += 1;
    }

    dirs.apply();
    Ok(files_unpacked)
}

/// List contents of `archive`, returning a vector of archive entries
pub fn list_archive<R>(
    mut archive: ZipArchive<R>,
    password: Option<&[u8]>,
) -> impl Iterator<Item = Result<FileInArchive>>
where
    R: Read + Seek,
{
    let password = password.map(|p| p.to_owned());

    (0..archive.len()).map(move |idx| {
        // The names and sizes are not encrypted, so they are read without the password
        let file = archive.by_index_raw(idx)?;

        let path = match entry_path(&file) {
            Some(path) => path,
            None => file.mangled_name()?,
        };
        let size = Some(file.size());
        let is_dir = file.is_dir();
        let is_symlink = file.unix_mode().is_some_and(|mode| mode & 0o170000 == 0o120000);
        drop(file);

        let file_type = if is_dir {
            ListFileType::Directory
        } else if is_symlink && let Some(target) = list_symlink_target(&mut archive, idx, password.as_deref()) {
            ListFileType::Symlink { target }
        } else {
            ListFileType::File
        };

        Ok(FileInArchive { path, file_type, size })
    })
}

/// Target of the symlink at `idx`, `None` if it cannot be read (e.g. it is encrypted and there is no password)
fn list_symlink_target<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    idx: usize,
    password: Option<&[u8]>,
) -> Option<PathBuf> {
    let mut file = match password {
        Some(password) => archive.by_index_decrypt(idx, password),
        None => archive.by_index(idx),
    }
    .ok()?;
    let target = read_symlink_target(&mut file).ok()?;
    Some(PathBuf::from(String::from_utf8_lossy(&target).into_owned()))
}

/// Compresses the archives given by `input_filenames` into the file given previously to `writer`.
pub fn build_archive<W>(
    input_filenames: &[PathBuf],
    output_path: &Path,
    writer: W,
    file_visibility_policy: FileVisibilityPolicy,
    follow_symlinks: bool,
    password: Option<&[u8]>,
) -> Result<W>
where
    W: Write + Seek,
{
    let mut writer = zip::ZipWriter::new(writer);
    let output_handle = Handle::from_path(output_path);

    // always use ZIP64 to allow compression of files larger than 4GB
    // the format is widely supported and the 20B cost is negligible
    let default_options = zip::write::SimpleFileOptions::default().large_file(true);
    let default_executable_options = default_options.unix_permissions(0o755);
    // Zip cannot encrypt entry names, only the data of files and symlinks
    let encrypted = |options: zip::write::SimpleFileOptions| match password {
        Some(password) => options.with_aes_encryption_bytes(zip::AesMode::Aes256, password),
        None => options,
    };

    // Vec of any filename that failed the UTF-8 check
    let invalid_unicode_filenames = get_invalid_utf8_paths(input_filenames);

    if !invalid_unicode_filenames.is_empty() {
        let error = FinalError::with_title("Cannot build zip archive")
            .detail("Zip archives require files to have valid UTF-8 paths")
            .detail(format!(
                "Files with invalid paths: {}",
                pretty_format_list_of_paths(&invalid_unicode_filenames),
            ));

        return Err(error.into());
    }

    let mut names = HashSet::new();
    for explicit_path in input_filenames {
        let previous_location = cd_into_same_dir_as(explicit_path)?;
        let _cwd_guard = crate::utils::CwdGuard::new(previous_location);

        // Unwrap safety:
        //   paths should be canonicalized by now, and the root directory rejected.
        let filename = explicit_path.file_name().unwrap();

        let iter = file_visibility_policy.workaround_build_walker_or_broken_link_path(explicit_path, filename);

        for entry in iter {
            let path = entry?;

            let (metadata, file_type) = {
                if follow_symlinks {
                    (path.metadata()?, read_file_type(canonicalize(&path)?)?)
                } else {
                    (path.symlink_metadata()?, read_file_type(&path)?)
                }
            };

            // Skip special files before anything opens the path, opening a fifo blocks
            let Some(file_type) = file_type else {
                warn_skipping_special_file(&path);
                continue;
            };

            // Avoid compressing the output file into itself
            if let Ok(handle) = output_handle.as_ref()
                && is_same_file_as_output(&path, handle)
            {
                warning!("Cannot compress {} into itself, skipping", PathFmt(output_path));
                continue;
            }

            // Zip refuses a name twice and only equal files or folders can have the same name here
            if !names.insert(path.clone()) {
                continue;
            }

            info!("Compressing {}", PathFmt(&path));

            #[cfg(unix)]
            let mode = metadata.permissions().mode();

            let entry_name = path.to_str().ok_or_else(zip_non_utf8_error(&path))?;
            // ZIP format requires forward slashes as path separators, regardless of platform
            let entry_name = entry_name.replace(std::path::MAIN_SEPARATOR, "/");

            match file_type {
                FileType::Regular => {
                    let options = if cfg!(not(unix)) && is_executable(&path) {
                        default_executable_options
                    } else {
                        default_options
                    };

                    let mut file = fs::File::open(&path)?;

                    #[cfg(unix)]
                    let options = options.unix_permissions(mode);
                    // Updated last modified time
                    let last_modified_time = options.last_modified_time(get_last_modified_time(&metadata));

                    writer.start_file(entry_name, encrypted(last_modified_time))?;
                    io::copy(&mut file, &mut writer)?;
                }
                FileType::Directory => {
                    let options = default_options.last_modified_time(get_last_modified_time(&metadata));
                    #[cfg(unix)]
                    let options = options.unix_permissions(mode);
                    // Directory entries have no data and get an invalid size when ZIP64 is forced on
                    writer.add_directory(entry_name, options.large_file(false))?;
                }
                FileType::Symlink => {
                    let target_path = path.read_link()?;
                    let target_name = target_path.to_str().ok_or_else(zip_non_utf8_error(&target_path))?;
                    // ZIP format requires forward slashes as path separators, regardless of platform
                    let target_name = target_name.replace(std::path::MAIN_SEPARATOR, "/");

                    // This approach writes the symlink target path as the content of the symlink entry.
                    // We detect symlinks during extraction by checking for the Unix symlink mode (0o120000) in the entry's permissions.
                    #[cfg(unix)]
                    let symlink_options = default_options.unix_permissions(0o120000 | (mode & 0o777));
                    #[cfg(windows)]
                    let symlink_options = default_options.unix_permissions(0o120777);

                    writer.add_symlink(entry_name, target_name, encrypted(symlink_options))?;
                }
            }
        }
    }

    let bytes = writer.finish()?;
    Ok(bytes)
}

/// Decode a symlink target's raw bytes into a path (lossless on Unix, lossy elsewhere).
pub(super) fn symlink_target_from_bytes(bytes: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
    }
}

fn display_zip_comment_if_exists<R: Read>(file: &ZipFile<'_, R>) {
    let comment = file.comment();
    if !comment.is_empty() {
        // Zip file comments seem to be pretty rare, but if they are used,
        // they may contain important information, so better show them
        //
        // "The .ZIP file format allows for a comment containing up to 65,535 (216−1) bytes
        // of data to occur at the end of the file after the central directory."
        //
        // If there happen to be cases of very long and unnecessary comments in
        // the future, maybe asking the user if he wants to display the comment
        // (informing him of its size) would be sensible for both normal and
        // accessibility mode..
        let name = file.name().unwrap_or_else(|_| String::from_utf8_lossy(file.name_raw()));
        info_accessible!("Found comment in {}: {}", name, comment);
    }
}

fn get_last_modified_time(metadata: &std::fs::Metadata) -> DateTime {
    metadata
        .modified()
        .ok()
        .and_then(|time| {
            let datetime = OffsetDateTime::from(time);
            let offset = UtcOffset::local_offset_at(datetime).unwrap_or(UtcOffset::UTC);
            zip_datetime_from_offset(datetime, offset)
        })
        .unwrap_or_default()
}

fn set_last_modified_time<R: Read>(zip_file: &ZipFile<'_, R>, output_file: &fs::File) -> Result<()> {
    if let Some(modification_time) = modified_time(zip_file) {
        output_file.file().set_modified(modification_time)?;
    }

    Ok(())
}

/// Modification time of a zip entry, which zip stores in local time
fn modified_time<R: Read>(zip_file: &ZipFile<'_, R>) -> Option<SystemTime> {
    let datetime = PrimitiveDateTime::try_from(zip_file.last_modified()?).ok()?;
    let offset = local_offset_for(datetime).unwrap_or(UtcOffset::UTC);
    Some(system_time_from_local_datetime(datetime, offset))
}

fn zip_datetime_from_offset(datetime: OffsetDateTime, offset: UtcOffset) -> Option<DateTime> {
    let local = datetime.to_offset(offset);
    DateTime::try_from(PrimitiveDateTime::new(local.date(), local.time())).ok()
}

fn local_offset_for(datetime: PrimitiveDateTime) -> Option<UtcOffset> {
    let mut offset = UtcOffset::local_offset_at(datetime.assume_utc()).ok()?;

    for _ in 0..2 {
        let next = UtcOffset::local_offset_at(datetime.assume_offset(offset)).ok()?;
        if next == offset {
            break;
        }
        offset = next;
    }

    Some(offset)
}

fn system_time_from_local_datetime(datetime: PrimitiveDateTime, offset: UtcOffset) -> SystemTime {
    datetime.assume_offset(offset).into()
}

/// Some programs write garbage as the mode but a real one has a file type or lets the owner read
fn valid_unix_permissions(mode: u32) -> Option<u32> {
    (mode & 0o170400 != 0).then(|| sanitize_archive_mode(mode))
}

#[cfg(unix)]
fn unix_set_permissions<R: Read>(file_path: &Path, file: &ZipFile<'_, R>) -> Result<()> {
    use std::fs::Permissions;

    // Apply the entry's permissions only when it carries a valid Unix mode.
    if let Some(mode) = file.unix_mode().and_then(valid_unix_permissions) {
        fs::set_permissions(file_path, Permissions::from_mode(mode & !*crate::UMASK))?;
    }

    Ok(())
}

fn zip_non_utf8_error<'a>(path: &'a Path) -> impl Fn() -> FinalError + 'a {
    || {
        FinalError::with_title("Zip requires that all paths are valid UTF-8")
            .detail(format!("File {} has a non-UTF-8 path", PathFmt(path)))
    }
}

/// Read a symlink target, longer targets cannot exist and would only fill memory
pub(super) fn read_symlink_target(file: impl Read) -> io::Result<Vec<u8>> {
    const MAX_TARGET_LEN: u64 = 4096;
    let mut target = Vec::new();
    file.take(MAX_TARGET_LEN + 1).read_to_end(&mut target)?;
    if target.len() as u64 > MAX_TARGET_LEN {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "symlink target is too long"));
    }
    Ok(target)
}

#[cfg(test)]
mod tests {
    use time::{Date, Month, Time};

    use super::*;

    #[test]
    fn zip_timestamps_round_trip_with_offset() {
        let date = Date::from_calendar_date(2026, Month::February, 7).unwrap();
        let local = PrimitiveDateTime::new(date, Time::from_hms(10, 6, 50).unwrap());
        let offset = UtcOffset::from_hms(-6, 0, 0).unwrap();
        let instant = local.assume_offset(offset);

        let datetime = zip_datetime_from_offset(instant, offset).unwrap();
        assert_eq!(PrimitiveDateTime::try_from(datetime).unwrap(), local);

        let system_time = system_time_from_local_datetime(local, offset);
        assert_eq!(
            OffsetDateTime::from(system_time).unix_timestamp(),
            instant.unix_timestamp()
        );
    }

    #[test]
    fn zip_timestamps_round_trip_with_local_offset() {
        let instant = Date::from_calendar_date(2026, Month::February, 7)
            .unwrap()
            .with_hms(12, 34, 56)
            .unwrap()
            .assume_utc();
        let offset = UtcOffset::local_offset_at(instant).unwrap();
        let datetime = zip_datetime_from_offset(instant, offset).unwrap();
        let local = PrimitiveDateTime::try_from(datetime).unwrap();
        let resolved_offset = local_offset_for(local).unwrap();
        let system_time = system_time_from_local_datetime(local, resolved_offset);
        assert_eq!(
            OffsetDateTime::from(system_time).unix_timestamp(),
            instant.unix_timestamp()
        );
    }
}
