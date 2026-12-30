//! One prepared picture on disk: a short header, then the GPU's own bytes.

use std::fs::File;
use std::io::{Error, ErrorKind, Read, Result, Write};
use std::path::Path;

use super::layout::{StoredFormat, StoredPicture};

const MAGIC: [u8; 8] = *b"VPWPIC\0\0";
/// The magic and five little-endian numbers.
const HEADER_BYTES: usize = 28;

struct Header {
    width: u32,
    height: u32,
    format: StoredFormat,
    levels: u32,
    translucent: bool,
}

impl Header {
    fn pixel_bytes(&self) -> u64 {
        self.format.bytes((self.width, self.height), self.levels)
    }
}

pub(super) fn write(path: &Path, picture: &StoredPicture) -> Result<()> {
    let mut file = File::create(path)?;
    file.write_all(&MAGIC)?;
    for field in [
        picture.width,
        picture.height,
        picture.format.number(),
        picture.levels,
        u32::from(picture.translucent),
    ] {
        file.write_all(&field.to_le_bytes())?;
    }
    file.write_all(&picture.bytes)
}

/// Whether a whole picture is stored there, and if so whether it can be seen
/// through.
pub(super) fn is_translucent(path: &Path) -> Result<bool> {
    open(path).map(|(_, header)| header.translucent)
}

pub(super) fn read(path: &Path) -> Result<StoredPicture> {
    let (mut file, header) = open(path)?;
    let mut bytes = vec![0; header.pixel_bytes() as usize];
    file.read_exact(&mut bytes)?;
    Ok(StoredPicture {
        width: header.width,
        height: header.height,
        format: header.format,
        levels: header.levels,
        translucent: header.translucent,
        bytes,
    })
}

fn invalid(reason: &str) -> Error {
    Error::new(ErrorKind::InvalidData, reason)
}

/// Leaves the file at its first pixel.
fn open(path: &Path) -> Result<(File, Header)> {
    let mut file = File::open(path)?;
    let mut bytes = [0; HEADER_BYTES];
    file.read_exact(&mut bytes)?;
    let (magic, fields) = bytes.split_at(MAGIC.len());
    if magic != MAGIC {
        return Err(invalid("not a prepared picture"));
    }
    let field = |i: usize| u32::from_le_bytes(fields.as_chunks::<4>().0[i]);
    let header = Header {
        width: field(0),
        height: field(1),
        format: StoredFormat::from_number(field(2)).ok_or_else(|| invalid("unknown format"))?,
        levels: field(3),
        translucent: field(4) != 0,
    };
    if file.metadata()?.len() != HEADER_BYTES as u64 + header.pixel_bytes() {
        return Err(invalid("the picture is cut short"));
    }
    Ok((file, header))
}
