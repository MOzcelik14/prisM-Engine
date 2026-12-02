//! Bounded EBML (Extensible Binary Meta Language, RFC 8794) primitive readers.

use media_core::{MediaError, Result};
use media_io::{ByteReader, MediaSource};

/// Maximum metadata or `Tracks`/`CodecPrivate`/`SeekHead` payload (16 MiB).
pub(crate) const MAX_METADATA_BYTES: usize = 16 * 1024 * 1024;

/// Maximum total indexed packet frames across a Matroska/`WebM` file.
pub(crate) const MAX_PACKETS_PER_FILE: usize = 10_000_000;

/// Maximum single compressed packet payload (64 MiB).
pub(crate) const MAX_PACKET_BYTES: usize = 64 * 1024 * 1024;

/// Parsed EBML element header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EbmlHeader {
    /// Raw 1..=4-byte EBML Element ID with marker bit intact.
    pub id: u32,
    /// Element payload size in bytes, or `None` for unknown-size elements.
    pub size: Option<u64>,
    /// Byte offset where the element header starts.
    pub header_offset: u64,
    /// Byte offset where the element payload begins.
    pub data_offset: u64,
}

impl EbmlHeader {
    /// Returns the exclusive end offset of this element if size is known.
    pub(crate) fn end_offset(self) -> Option<u64> {
        self.size.and_then(|s| self.data_offset.checked_add(s))
    }
}

/// Reads the next EBML element header starting at the current stream position,
/// returning `Ok(None)` cleanly at EOF or when `limit` is reached.
pub(crate) fn read_element_header<S: MediaSource>(
    reader: &mut ByteReader<S>,
    limit: Option<u64>,
) -> Result<Option<EbmlHeader>> {
    let header_offset = reader.inner_mut().position()?;
    if limit.is_some_and(|lim| header_offset >= lim) {
        return Ok(None);
    }
    if let Some(total_len) = reader.inner_mut().len()
        && header_offset >= total_len
    {
        return Ok(None);
    }

    let b0 = match reader.read_u8() {
        Ok(b) => b,
        Err(MediaError::UnexpectedEof) => return Ok(None),
        Err(err) => return Err(err),
    };
    if b0 == 0 {
        return Err(MediaError::InvalidData(
            "invalid EBML element ID with leading zero".to_owned(),
        ));
    }

    let id_len = b0.leading_zeros() as usize + 1;
    if id_len > 4 {
        return Err(MediaError::InvalidData(format!(
            "EBML element ID length {id_len} exceeds 4 bytes"
        )));
    }

    let mut id = u32::from(b0);
    for _ in 1..id_len {
        id = (id << 8) | u32::from(reader.read_u8()?);
    }

    let (raw_size, size_len) = read_vint_u64(reader)?;
    let unknown_sentinel = if size_len == 8 {
        0x00FF_FFFF_FFFF_FFFF_u64
    } else {
        (1_u64 << (7 * size_len)) - 1
    };
    let size = if raw_size == unknown_sentinel {
        None
    } else {
        Some(raw_size)
    };

    let data_offset = reader.inner_mut().position()?;
    if let Some(lim) = limit
        && data_offset > lim
    {
        return Err(MediaError::InvalidData(
            "EBML element header exceeds parent bounds".to_owned(),
        ));
    }

    Ok(Some(EbmlHeader {
        id,
        size,
        header_offset,
        data_offset,
    }))
}

/// Reads a variable-size EBML VINT unsigned integer (`1..=8` bytes), returning
/// `(value_without_marker_bit, byte_length)`.
pub(crate) fn read_vint_u64<S: MediaSource>(reader: &mut ByteReader<S>) -> Result<(u64, usize)> {
    let b0 = reader.read_u8()?;
    if b0 == 0 {
        return Err(MediaError::InvalidData(
            "invalid EBML VINT with zero marker byte".to_owned(),
        ));
    }
    let len = b0.leading_zeros() as usize + 1;
    let mask = if len == 8 {
        0_u8
    } else {
        u8::try_from((1_u16 << (8 - len)) - 1).unwrap_or(0)
    };
    let mut val = u64::from(b0 & mask);
    for _ in 1..len {
        val = (val << 8) | u64::from(reader.read_u8()?);
    }
    Ok((val, len))
}

/// Reads an EBML signed VINT (used in EBML lacing frame-size deltas).
pub(crate) fn read_signed_vint_i64<S: MediaSource>(reader: &mut ByteReader<S>) -> Result<i64> {
    let (raw, len) = read_vint_u64(reader)?;
    let bias = (1_i64 << (7 * len - 1)) - 1;
    let signed = i64::try_from(raw)
        .map_err(|_| MediaError::InvalidData("EBML signed VINT overflows i64".to_owned()))?;
    Ok(signed - bias)
}

/// Reads an EBML big-endian unsigned integer (`0..=8` bytes).
pub(crate) fn read_uint<S: MediaSource>(reader: &mut ByteReader<S>, size: u64) -> Result<u64> {
    if size > 8 {
        return Err(MediaError::InvalidData(format!(
            "EBML uint size {size} exceeds 8 bytes"
        )));
    }
    let mut val = 0_u64;
    for _ in 0..size {
        val = (val << 8) | u64::from(reader.read_u8()?);
    }
    Ok(val)
}

/// Reads an EBML big-endian IEEE-754 float (`0`, `4`, or `8` bytes).
pub(crate) fn read_float<S: MediaSource>(reader: &mut ByteReader<S>, size: u64) -> Result<f64> {
    match size {
        0 => Ok(0.0),
        4 => {
            let mut buf = [0_u8; 4];
            reader.read_exact(&mut buf)?;
            Ok(f64::from(f32::from_be_bytes(buf)))
        }
        8 => {
            let mut buf = [0_u8; 8];
            reader.read_exact(&mut buf)?;
            Ok(f64::from_be_bytes(buf))
        }
        other => Err(MediaError::InvalidData(format!(
            "invalid EBML float size {other} bytes"
        ))),
    }
}

/// Reads a bounded EBML ASCII/UTF-8 string element, stripping trailing NUL padding.
pub(crate) fn read_string<S: MediaSource>(reader: &mut ByteReader<S>, size: u64) -> Result<String> {
    let len = usize::try_from(size)
        .map_err(|_| MediaError::InvalidData("EBML string size overflows usize".to_owned()))?;
    let bytes = reader.read_vec_bounded(len, MAX_METADATA_BYTES)?;
    let trimmed_len = bytes
        .iter()
        .rposition(|&b| b != 0)
        .map_or(0, |last| last + 1);
    Ok(String::from_utf8_lossy(&bytes[..trimmed_len]).into_owned())
}
