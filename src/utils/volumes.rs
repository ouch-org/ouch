//! Split archives whose volumes are plain byte slices of one archive.

use std::{
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

use fs_err as fs;

use crate::{
    error::{Error, FinalError, Result},
    extension::split_7z_base,
    utils::PathFmt,
};

/// The next volumes of a rar input, unrar opens them by name inside the sandbox
pub fn rar_volumes(path: &Path) -> Vec<PathBuf> {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return Vec::new();
    };
    let Some(stem) = name
        .get(..name.len().saturating_sub(4))
        .filter(|_| name.to_ascii_lowercase().ends_with(".rar"))
    else {
        return Vec::new();
    };
    let extension = &name[stem.len()..];
    // unrar names new style volumes x.part1.rar, x.part2.rar and keeps leading zeros
    let base = stem.trim_end_matches(|c: char| c.is_ascii_digit());
    let number = &stem[base.len()..];
    let new_style = (!number.is_empty() && base.to_ascii_lowercase().ends_with(".part")).then_some((base, number));
    let next_name = |index: usize| match new_style {
        Some((base, number)) => {
            let next = number.parse::<usize>().ok()? + index + 1;
            Some(format!("{base}{next:0width$}{extension}", width = number.len()))
        }
        // unrar names RAR4 volumes x.rar, x.r00, x.r01 and so on
        None => {
            let letter = char::from(extension.as_bytes()[1] + u8::try_from(index / 100).ok()?);
            Some(format!("{stem}.{letter}{:02}", index % 100))
        }
    };
    (0..)
        .map_while(next_name)
        .map(|name| path.with_file_name(name))
        // skip a volume that is a symlink instead of following it outside the input set
        .take_while(|volume| fs::symlink_metadata(volume).is_ok_and(|meta| meta.is_file()))
        .collect()
}

/// Lists all volumes of a split 7z archive from its first volume `archive.7z.001` and nothing for other paths.
pub fn split_7z_volumes(path: &Path) -> Result<Vec<PathBuf>> {
    let Some(base) = split_7z_base(path) else {
        return Ok(Vec::new());
    };
    let mut volumes: Vec<PathBuf> = (1..)
        .map(|number| volume_path(&base, number))
        // skip a volume that is a symlink instead of following it outside the input set
        .take_while(|volume| fs::symlink_metadata(volume).is_ok_and(|meta| meta.is_file()))
        .collect();
    if volumes.is_empty() {
        return Ok(volumes);
    }

    // Files after the last volume are left out by the archive length from the start header
    let mut reader = MultiVolumeReader::open(&volumes)?;
    let mut header = [0; 32];
    // A header that cannot be read or is not 7z is reported when the archive itself is read
    if reader.read_exact(&mut header).is_err() || !header.starts_with(&[0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C]) {
        return Ok(volumes);
    }
    // The 32 byte start header holds the next header offset at byte 12 and its size at byte 20
    let field = |at: usize| u64::from_le_bytes(header[at..at + 8].try_into().expect("8 bytes"));
    let length = 32u64.saturating_add(field(12)).saturating_add(field(20));
    if length > reader.offsets[volumes.len()] {
        let next = volume_path(&base, volumes.len() + 1);
        return Err(Error::Custom {
            reason: FinalError::with_title(format!("Split archive {} is incomplete", PathFmt(&base)))
                .detail(format!("Next volume {} not found", PathFmt(&next))),
        });
    }
    volumes.truncate(reader.offsets.partition_point(|&start| start < length));
    Ok(volumes)
}

/// Drops `archive.7z.002` and later volumes when the first volume `archive.7z.001` is also given.
pub fn without_later_volumes(mut files: Vec<PathBuf>) -> Vec<PathBuf> {
    let bases: Vec<PathBuf> = files.iter().filter_map(|file| split_7z_base(file)).collect();
    files.retain(|file| {
        let later = file
            .extension()
            .and_then(|number| number.to_str())
            .is_some_and(|number| {
                number.len() == 3 && number > "001" && number.bytes().all(|byte| byte.is_ascii_digit())
            });
        !(later && bases.contains(&file.with_extension("")))
    });
    files
}

/// Path of volume `number` of the split archive `base`.
fn volume_path(base: &Path, number: usize) -> PathBuf {
    let mut name = base.as_os_str().to_owned();
    name.push(format!(".{number:03}"));
    PathBuf::from(name)
}

/// Reads files one after another as one seekable stream with only one file open at a time.
pub struct MultiVolumeReader {
    paths: Vec<PathBuf>,
    /// Start offset of each volume followed by the total length
    offsets: Vec<u64>,
    position: u64,
    open_volume: Option<(usize, fs::File)>,
}

impl MultiVolumeReader {
    pub fn open(paths: &[PathBuf]) -> io::Result<Self> {
        let mut offsets = vec![0];
        for path in paths {
            offsets.push(offsets[offsets.len() - 1] + fs::metadata(path)?.len());
        }
        Ok(Self {
            paths: paths.to_vec(),
            offsets,
            position: 0,
            open_volume: None,
        })
    }
}

impl Read for MultiVolumeReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // The last volume that starts at or before the position holds it
        let index = self.offsets.partition_point(|&start| start <= self.position) - 1;
        if index >= self.paths.len() {
            return Ok(0);
        }
        let file = match &mut self.open_volume {
            Some((open, file)) if *open == index => file,
            slot => &mut slot.insert((index, fs::File::open(&self.paths[index])?)).1,
        };
        file.seek(SeekFrom::Start(self.position - self.offsets[index]))?;
        let remaining = self.offsets[index + 1] - self.position;
        let len = buf.len().min(usize::try_from(remaining).unwrap_or(usize::MAX));
        let read = file.read(&mut buf[..len])?;
        // A volume that shrank after open must not look like the end of the archive
        if read == 0 && len > 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.position += read as u64;
        Ok(read)
    }
}

impl Seek for MultiVolumeReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let total = self.offsets[self.paths.len()];
        let position = match pos {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::End(offset) => total.checked_add_signed(offset),
            SeekFrom::Current(offset) => self.position.checked_add_signed(offset),
        };
        self.position = position.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.position)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_and_seeks_across_volumes() {
        let dir = tempfile::tempdir().unwrap();
        let paths: Vec<PathBuf> = ["abc", "", "defg", "h"]
            .iter()
            .enumerate()
            .map(|(index, data)| {
                let path = dir.path().join(format!("archive.7z.{:03}", index + 1));
                std::fs::write(&path, data).unwrap();
                path
            })
            .collect();
        let mut reader = MultiVolumeReader::open(&paths).unwrap();

        let mut data = String::new();
        reader.read_to_string(&mut data).unwrap();
        assert_eq!(data, "abcdefgh");

        assert_eq!(reader.seek(SeekFrom::End(-5)).unwrap(), 3);
        assert_eq!(reader.seek(SeekFrom::Current(1)).unwrap(), 4);
        let mut buf = [0; 3];
        reader.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"efg");
        assert!(reader.seek(SeekFrom::Current(-8)).is_err());
        assert_eq!(reader.seek(SeekFrom::Start(20)).unwrap(), 20);
        assert_eq!(reader.read(&mut buf).unwrap(), 0);
    }

    #[test]
    fn rar_volumes_handles_multibyte_utf8_names() {
        let dir = tempfile::tempdir().unwrap();

        // Non-ASCII stem ending in a multi-byte UTF-8 character or digit after a multi-byte char
        let plain = dir.path().join("café.rar");
        let plain_next = dir.path().join("café.r00");
        std::fs::write(&plain, b"").unwrap();
        std::fs::write(&plain_next, b"").unwrap();
        assert_eq!(rar_volumes(&plain), vec![plain_next]);

        let digit_after_utf8 = dir.path().join("café1.rar");
        std::fs::write(&digit_after_utf8, b"").unwrap();
        assert!(rar_volumes(&digit_after_utf8).is_empty());

        let part1 = dir.path().join("café.part01.rar");
        let part2 = dir.path().join("café.part02.rar");
        std::fs::write(&part1, b"").unwrap();
        std::fs::write(&part2, b"").unwrap();
        assert_eq!(rar_volumes(&part1), vec![part2]);
    }
}
