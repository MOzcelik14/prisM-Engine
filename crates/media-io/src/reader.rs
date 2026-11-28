//! Bounded byte-level binary reader for container and bitstream parsing.

use std::io::Read;

use media_core::{MediaError, Result};

/// Endian-aware binary reader with explicit allocation bounds.
#[derive(Debug)]
pub struct ByteReader<R> {
    inner: R,
}

impl<R: Read> ByteReader<R> {
    /// Wraps an underlying reader.
    pub const fn new(inner: R) -> Self {
        Self { inner }
    }

    /// Consumes the `ByteReader` and returns the inner reader.
    pub fn into_inner(self) -> R {
        self.inner
    }

    /// Returns a mutable reference to the inner reader.
    pub fn inner_mut(&mut self) -> &mut R {
        &mut self.inner
    }

    /// Reads an exact number of bytes into `buf`.
    pub fn read_exact(&mut self, buf: &mut [u8]) -> Result<()> {
        Ok(self.inner.read_exact(buf)?)
    }

    /// Reads a single unsigned byte.
    pub fn read_u8(&mut self) -> Result<u8> {
        let mut buf = [0_u8; 1];
        self.read_exact(&mut buf)?;
        Ok(buf[0])
    }

    /// Reads a big-endian `u16`.
    pub fn read_u16_be(&mut self) -> Result<u16> {
        let mut buf = [0_u8; 2];
        self.read_exact(&mut buf)?;
        Ok(u16::from_be_bytes(buf))
    }

    /// Reads a little-endian `u16`.
    pub fn read_u16_le(&mut self) -> Result<u16> {
        let mut buf = [0_u8; 2];
        self.read_exact(&mut buf)?;
        Ok(u16::from_le_bytes(buf))
    }

    /// Reads a big-endian `u32`.
    pub fn read_u32_be(&mut self) -> Result<u32> {
        let mut buf = [0_u8; 4];
        self.read_exact(&mut buf)?;
        Ok(u32::from_be_bytes(buf))
    }

    /// Reads a big-endian 24-bit unsigned integer into the lower 24 bits of a `u32`
    /// (common in ISO BMFF `FullBox` flags).
    pub fn read_u24_be(&mut self) -> Result<u32> {
        let mut buf = [0_u8; 3];
        self.read_exact(&mut buf)?;
        Ok((u32::from(buf[0]) << 16) | (u32::from(buf[1]) << 8) | u32::from(buf[2]))
    }

    /// Reads a big-endian `i16`.
    pub fn read_i16_be(&mut self) -> Result<i16> {
        let mut buf = [0_u8; 2];
        self.read_exact(&mut buf)?;
        Ok(i16::from_be_bytes(buf))
    }

    /// Reads a big-endian `i32`.
    pub fn read_i32_be(&mut self) -> Result<i32> {
        let mut buf = [0_u8; 4];
        self.read_exact(&mut buf)?;
        Ok(i32::from_be_bytes(buf))
    }

    /// Reads a little-endian `u32`.
    pub fn read_u32_le(&mut self) -> Result<u32> {
        let mut buf = [0_u8; 4];
        self.read_exact(&mut buf)?;
        Ok(u32::from_le_bytes(buf))
    }

    /// Reads a big-endian `u64`.
    pub fn read_u64_be(&mut self) -> Result<u64> {
        let mut buf = [0_u8; 8];
        self.read_exact(&mut buf)?;
        Ok(u64::from_be_bytes(buf))
    }

    /// Reads a 4-byte `FourCC` tag (common in ISO BMFF / MP4 boxes).
    pub fn read_fourcc(&mut self) -> Result<[u8; 4]> {
        let mut buf = [0_u8; 4];
        self.read_exact(&mut buf)?;
        Ok(buf)
    }

    /// Reads exactly `len` bytes into a newly allocated `Vec<u8>`,
    /// rejecting any request that exceeds `max_bytes` to prevent unbounded allocation
    /// on malformed or adversarial inputs.
    pub fn read_vec_bounded(&mut self, len: usize, max_bytes: usize) -> Result<Vec<u8>> {
        if len > max_bytes {
            return Err(MediaError::InvalidData(format!(
                "requested allocation of {len} bytes exceeds limit of {max_bytes} bytes"
            )));
        }
        let mut buf = vec![0_u8; len];
        self.read_exact(&mut buf)?;
        Ok(buf)
    }
}
