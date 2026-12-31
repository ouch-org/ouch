//! Contains RAR-specific building and unpacking functions

use std::{
    path::{Path, PathBuf},
    sync::Mutex,
};

use fs_err as fs;
use rars::{
    Archive, ArchiveFamily, ArchiveMember, ArchiveReadOptions, ArchiveReader, ErrorKind, ExtractDirOptions,
    ExtractionErrorAction, MarkOfTheWeb, OverwritePolicy, SymlinkPolicy, VolumeMembers, drop_incomplete_members,
    extract_volumes_to_dir,
};

use crate::{
    QuestionPolicy,
    error::{Error, FinalError, Result},
    info,
    list::{FileInArchive, ListFileType},
    utils::{
        BytesFmt, CreatedDirs, PathFmt, canonical_dest_inside_root, create_symlink, mark_entry_failed,
        max_decompressed_bytes, rar_volumes, resolve_extraction_conflict, set_permission_mode, skip_link,
        validate_dest_inside_root, validate_entry_path,
    },
    warning,
};

/// Limits the memory that a RAR 7 archive can ask for
const MAX_DICTIONARY_BYTES: u64 = 4 << 30;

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
    // Other users must not reach the files before they get their final mode
    dirs.note_refused(set_permission_mode(staging.path(), 0o700));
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
            // rars set the stored mode and entries cannot be moved out of a read-only folder
            dirs.note_refused(set_permission_mode(&source, 0o700));
            files_unpacked += 1 + move_into_place(root, &source, output_folder, dirs, question_policy)?;
        } else if let Some(target) = resolve_extraction_conflict(&dest, question_policy)? {
            let target = canonical_dest_inside_root(output_folder, &target)?;
            // rars sets the stored mode without the umask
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
    let (mut volumes, mut problems) = open_volumes(archive_path, password)?;
    for member in volumes.iter().flat_map(Archive::members) {
        validate_entry_path(&entry_path(&member))?;
    }

    problems.extend(take_out_damage(&mut volumes));
    let problems = Mutex::new(problems);
    let skip_failed = |_: &ArchiveMember, err: &rars::Error| {
        if err.kind() == ErrorKind::PasswordRequired {
            return Ok(ExtractionErrorAction::Abort);
        }
        let mut problems = problems.lock().expect("never panics while locked");
        problems.push(err.to_string());
        Ok(ExtractionErrorAction::Continue)
    };
    let mut read = ArchiveReadOptions::with_optional_password(password)
        .with_max_rar50_dictionary_bytes(MAX_DICTIONARY_BYTES)
        .with_member_error_handler(&skip_failed);
    // rars extracts only one entry at a time when a limit is set
    read.max_total_output_bytes = Some(max_decompressed_bytes()).filter(|limit| *limit != u64::MAX);
    let options = ExtractDirOptions::new()
        .with_read_options(read)
        // A later entry replaces an earlier one of the same name
        .with_overwrite(OverwritePolicy::Always)
        .with_motw(MarkOfTheWeb::Off);
    let mut extracted = extract_volumes_to_dir(&volumes, output_folder, &options);
    // Windows and drives like exFAT can refuse links and rars stops at the first one
    if matches!(&extracted, Err(err) if err.kind() == ErrorKind::Io)
        && let Err(err) =
            tempfile::Builder::new().make_in(output_folder, |path| create_symlink("target".as_ref(), path))
    {
        warning!("Skipped the links of {}: {err}", PathFmt(archive_path));
        mark_entry_failed();
        extracted = extract_volumes_to_dir(&volumes, output_folder, &options.with_symlinks(SymlinkPolicy::Skip));
    }

    for link in extracted?.skipped_links {
        let [name, target] = [link.name, link.target].map(|path| String::from_utf8_lossy(&path).into_owned());
        skip_link(name.as_ref(), target.as_ref(), "it leads out of the output folder");
    }
    let problems = problems.into_inner().expect("never panics while locked");
    damage_error(archive_path, problems).map_or(Ok(()), Err)
}

/// Read the headers of an archive and its next volumes and describe the volume that cannot be read
fn open_volumes(archive_path: &Path, password: Option<&[u8]>) -> Result<(Vec<Archive>, Vec<String>)> {
    // With salvage the entries after a damaged header are still found
    let options = ArchiveReadOptions::with_optional_password(password).with_salvage(true);
    let mut volumes = vec![ArchiveReader::read_path_with_options(archive_path, options)?];
    let mut problems = Vec::new();
    for path in rar_volumes(archive_path) {
        // Old volumes do not say whether another one follows
        if volumes.last().and_then(Archive::has_next_volume) == Some(false) {
            break;
        }
        match ArchiveReader::read_path_with_options(&path, options) {
            Ok(volume) => volumes.push(volume),
            // The files in the volumes before it can still be unpacked
            Err(err) => {
                problems.push(format!("{}: {err}", PathFmt(&path)));
                break;
            }
        }
    }
    Ok((volumes, problems))
}

/// Remove files that need a missing volume and describe everything that is damaged or missing
fn take_out_damage(volumes: &mut [Archive]) -> Vec<String> {
    let mut problems = Vec::new();
    for volume in &*volumes {
        problems.extend(volume.header_damage().iter().map(ToString::to_string));
        let cut = volume.truncation().filter(|cut| !cut.members_complete);
        problems.extend(cut.map(ToString::to_string));
    }
    if volumes.last().and_then(Archive::has_next_volume) == Some(true) {
        problems.push("the next volume is missing or cannot be read".into());
    }
    for member in drop_incomplete_members(volumes) {
        let name = String::from_utf8_lossy(&member.name);
        problems.push(format!("{name:?} is split and a volume with a part of it is missing"));
    }
    problems
}

fn damage_error(archive_path: &Path, problems: Vec<String>) -> Option<Error> {
    if problems.is_empty() {
        return None;
    }
    let error = FinalError::with_title(format!("{} could not be read completely", PathFmt(archive_path)));
    Some(problems.into_iter().fold(error, FinalError::detail).into())
}

fn entry_path(member: &ArchiveMember) -> PathBuf {
    let name = member.meta.name_lossy();
    match member.meta.family {
        ArchiveFamily::Rar50Plus => name.into(),
        // Older formats separate folders with a backslash too
        _ => name.replace('\\', "/").into(),
    }
}

/// List contents of `archive_path`, returning a vector of archive entries
pub fn list_archive(
    archive_path: &Path,
    password: Option<&[u8]>,
) -> Result<impl Iterator<Item = Result<FileInArchive>> + use<>> {
    let (mut volumes, mut problems) = open_volumes(archive_path, password)?;
    problems.extend(take_out_damage(&mut volumes));
    let error = damage_error(archive_path, problems);

    // Joins the parts of files that are split over several volumes
    let mut members = VolumeMembers::new();
    for volume in &volumes {
        members.push(volume)?;
    }
    let entries = members.finish()?.into_iter().map(|member| {
        Ok(FileInArchive {
            path: entry_path(&member),
            file_type: if member.meta.is_directory {
                ListFileType::Directory
            } else {
                ListFileType::File
            },
            size: Some(member.meta.unpacked_size),
        })
    });
    Ok(entries.chain(error.map(Err)))
}

pub fn no_compression() -> Error {
    Error::UnsupportedFormat {
        reason: "Creating RAR archives is not allowed due to licensing restrictions.".into(),
    }
}
