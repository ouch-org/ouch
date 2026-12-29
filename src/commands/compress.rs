use std::{
    io::{self, BufWriter, Cursor, Seek, Write},
    num::NonZeroU64,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

use fs_err as fs;
use gzp::par::compress::{ParCompress, ParCompressBuilder};

use super::warn_user_about_loading_sevenz_in_memory;
use crate::{
    BUFFER_CAPACITY, QuestionAction, QuestionPolicy, Result, archive,
    commands::warn_user_about_loading_zip_in_memory,
    extension::{CompressionFormat::*, Extension, split_first_compression_format},
    info_accessible,
    utils::{
        BytesFmt, FileVisibilityPolicy, file_size,
        io::lock_and_flush_output_stdio,
        threads::{logical_thread_count, physical_thread_count},
        user_wants_to_continue,
    },
};

/// Compress files into `output_file`.
///
/// # Arguments:
/// - `files`: is the list of paths to be compressed: ["dir/file1.txt", "dir/file2.txt"]
/// - `extensions`: is a list of compression formats for compressing, example: [Tar, Gz] (in compression order)
/// - `output_file` is the resulting compressed file name, example: "archive.tar.gz"
///
/// # Return value
/// - Returns `Ok(true)` if compressed all files normally.
/// - Returns `Ok(false)` if user opted to abort compression mid-way.
pub fn compress_files(
    files: Vec<PathBuf>,
    extensions: Vec<Extension>,
    output_file: fs::File,
    output_path: &Path,
    follow_symlinks: bool,
    question_policy: QuestionPolicy,
    file_visibility_policy: FileVisibilityPolicy,
    level: Option<i16>,
    password: Option<&[u8]>,
) -> Result<bool> {
    // The output gets its final mode before any data is written
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        // A single compressed file keeps the exact mode of its input without special bits
        let mode = match extensions[0].is_archive() {
            true => 0o666 & !*crate::UMASK,
            false => fs::metadata(&files[0])?.permissions().mode() & 0o777,
        };
        // Devices and pipes keep their mode
        if output_file.metadata()?.is_file() {
            output_file.set_permissions(std::fs::Permissions::from_mode(mode))?;
        }
    }

    // If the input files contain a directory, then the total size will be underestimated
    let write_error = Arc::new(OnceLock::new());
    let output_file = ErrorLatch {
        file: output_file,
        error: write_error.clone(),
    };
    let mut file_writer = BufWriter::with_capacity(BUFFER_CAPACITY, output_file);

    let (first_format, formats) = split_first_compression_format(&extensions);

    // zip and 7z seek in their output and write straight to it only when it is a regular file
    let output_is_file = file_writer.get_ref().file.metadata()?.is_file();
    if formats.is_empty() && matches!(first_format, Zip | SevenZip) && output_is_file {
        if first_format == Zip {
            let policy = file_visibility_policy;
            archive::zip::build_archive(
                &files,
                output_path,
                &mut file_writer,
                policy,
                follow_symlinks,
                level,
                password,
            )?;
        } else {
            archive::sevenz::build_archive(
                &files,
                output_path,
                &mut file_writer,
                file_visibility_policy,
                level,
                password,
            )?;
        }
        file_writer.flush()?;
        return Ok(true);
    }

    let mut writer: Box<dyn Send + Write> = Box::new(file_writer);

    // Grab previous encoder and wrap it inside of a new one
    let chain_writer_encoder = |format: &_, encoder| -> Result<_> {
        let encoder: Box<dyn Send + Write> = match format {
            Gzip => Box::new({
                // by default, ParCompress uses a default compression level of 3
                // instead of the regular default that flate2 uses
                let parz: ParCompress<gzp::deflate::Gzip, _> = ParCompressBuilder::new()
                    .compression_level(
                        level.map_or_else(Default::default, |l| gzp::Compression::new(l.clamp(0, 9) as u32)),
                    )
                    .num_threads(logical_thread_count())
                    .expect("gpz: num_threads must be greater than 0")
                    .from_writer(encoder);
                parz
            }),
            Bzip => Box::new(bzip2::write::BzEncoder::new(
                encoder,
                level.map_or_else(Default::default, |l| bzip2::Compression::new(l.clamp(1, 9) as u32)),
            )),
            Bzip3 => {
                #[cfg(not(feature = "bzip3"))]
                return Err(crate::Error::bzip3_no_support());

                #[cfg(feature = "bzip3")]
                Box::new(
                    // Use block size of 16 MiB
                    bzip3::write::Bz3Encoder::new(encoder, bzip3::BlockSize::DEFAULT),
                )
            }
            // the content checksum makes a corrupt file fail instead of decompressing to wrong data
            Lz4 => Box::new(
                lz4_flex::frame::FrameEncoder::with_frame_info(
                    lz4_flex::frame::FrameInfo::new().content_checksum(true),
                    encoder,
                )
                .auto_finish(),
            ),
            Lzma => {
                let options = level.map_or_else(Default::default, |l| {
                    lzma_rust2::LzmaOptions::with_preset(l.clamp(0, 9) as u32)
                });
                let writer = lzma_rust2::LzmaWriter::new_use_header(encoder, &options, None)?;
                Box::new(writer.auto_finish())
            }
            Xz => {
                let mut options = level.map_or_else(Default::default, |l| {
                    lzma_rust2::XzOptions::with_preset(l.clamp(0, 9) as u32)
                });
                let dict_size = options.lzma_options.dict_size as u64;
                options.set_block_size(NonZeroU64::new(dict_size));
                // Use up to 256 PHYSICAL cores for compression
                let writer = lzma_rust2::XzWriterMt::new(encoder, options, physical_thread_count() as u32)?;
                Box::new(writer.auto_finish())
            }
            Lzip => {
                let options = level.map_or_else(Default::default, |l| {
                    lzma_rust2::LzipOptions::with_preset(l.clamp(0, 9) as u32)
                });
                let writer = lzma_rust2::LzipWriter::new(encoder, options);
                Box::new(writer.auto_finish())
            }
            Snappy => Box::new({
                let parz: ParCompress<gzp::snap::Snap, _> = ParCompressBuilder::new()
                    .compression_level(gzp::par::compress::Compression::new(
                        level.map_or_else(Default::default, |l| l.clamp(0, 9) as u32),
                    ))
                    .num_threads(logical_thread_count())
                    .expect("gpz: num_threads must be greater than 0")
                    .from_writer(encoder);
                parz
            }),
            Zstd => {
                let mut zstd_encoder = zstd::stream::write::Encoder::new(
                    encoder,
                    level.map_or(zstd::DEFAULT_COMPRESSION_LEVEL, |l| {
                        (l as i32).clamp(zstd::zstd_safe::min_c_level(), zstd::zstd_safe::max_c_level())
                    }),
                )?;
                // Use all available PHYSICAL cores for compression
                zstd_encoder.multithread(physical_thread_count() as u32)?;
                // the checksum makes a corrupt file fail instead of decompressing to wrong data
                zstd_encoder.include_checksum(true)?;
                Box::new(zstd_encoder.auto_finish())
            }
            Brotli => {
                let default_level = 11; // Same as brotli CLI, default to highest compression
                let level = level.unwrap_or(default_level).clamp(0, 11) as u32;
                let win_size = 22; // default to 2^22 = 4 MiB window size
                Box::new(brotli::CompressorWriter::new(encoder, BUFFER_CAPACITY, level, win_size))
            }
            Tar | Zip | Rar | SevenZip => unreachable!(),
        };
        Ok(encoder)
    };

    for format in formats.iter().rev() {
        writer = chain_writer_encoder(format, writer)?;
    }

    match first_format {
        Gzip | Bzip | Bzip3 | Lz4 | Lzma | Xz | Lzip | Snappy | Zstd | Brotli => {
            writer = chain_writer_encoder(&first_format, writer)?;
            let mut reader = fs::File::open(&files[0])?;
            io::copy(&mut reader, &mut writer)?;
            info_accessible!("Input file size: {}", BytesFmt(file_size(&files[0])?));
        }
        Tar => {
            archive::tar::build_archive(
                &files,
                output_path,
                &mut writer,
                file_visibility_policy,
                follow_symlinks,
            )?;
            writer.flush()?;
        }
        Zip => {
            if !formats.is_empty() {
                // Make thread own locks to keep output messages adjacent
                let _locks = lock_and_flush_output_stdio();

                warn_user_about_loading_zip_in_memory();
                if !user_wants_to_continue(output_path, question_policy, QuestionAction::Compression)? {
                    return Ok(false);
                }
            }

            let mut vec_buffer = Cursor::new(vec![]);

            archive::zip::build_archive(
                &files,
                output_path,
                &mut vec_buffer,
                file_visibility_policy,
                follow_symlinks,
                level,
                password,
            )?;
            vec_buffer.rewind()?;
            io::copy(&mut vec_buffer, &mut writer)?;
        }
        Rar => {
            #[cfg(feature = "unrar")]
            return Err(archive::rar::no_compression());

            #[cfg(not(feature = "unrar"))]
            return Err(crate::Error::rar_no_support());
        }
        SevenZip => {
            if !formats.is_empty() {
                // Make thread own locks to keep output messages adjacent
                let _locks = lock_and_flush_output_stdio();

                warn_user_about_loading_sevenz_in_memory();
                if !user_wants_to_continue(output_path, question_policy, QuestionAction::Compression)? {
                    return Ok(false);
                }
            }

            let mut vec_buffer = Cursor::new(vec![]);
            archive::sevenz::build_archive(
                &files,
                output_path,
                &mut vec_buffer,
                file_visibility_policy,
                level,
                password,
            )?;
            vec_buffer.rewind()?;
            io::copy(&mut vec_buffer, &mut writer)?;
        }
    }

    // Encoders write their last data in drop where errors are lost
    drop(writer);
    if let Some(err) = write_error.get() {
        return Err(io::Error::new(err.kind(), err.to_string()).into());
    }

    Ok(true)
}

/// Keeps the first error of the output file because encoders that finish in drop ignore it
struct ErrorLatch {
    file: fs::File,
    error: Arc<OnceLock<io::Error>>,
}

impl Write for ErrorLatch {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.file.write(buf).inspect_err(|err| self.keep(err))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush().inspect_err(|err| self.keep(err))
    }
}

impl Seek for ErrorLatch {
    fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
        self.file.seek(pos).inspect_err(|err| self.keep(err))
    }
}

impl ErrorLatch {
    fn keep(&self, err: &io::Error) {
        let _ = self.error.set(io::Error::new(err.kind(), err.to_string()));
    }
}
