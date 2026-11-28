//! Media source traits and concrete file/memory implementations.

use std::fs::File;
use std::io::{BufReader, Cursor, Read, Seek, SeekFrom};
use std::path::Path;

use media_core::{MediaError, Result};

/// A readable, optionally seekable byte source for demuxers and parsers.
pub trait MediaSource: Read + Send {
    /// Returns `true` if the source supports random-access seeking.
    fn is_seekable(&self) -> bool;

    /// Returns the total byte length of the source, if known.
    fn len(&self) -> Option<u64>;

    /// Returns `true` if the source is known to have zero bytes.
    fn is_empty(&self) -> bool {
        self.len() == Some(0)
    }

    /// Returns the current byte offset from the start of the source.
    fn position(&mut self) -> Result<u64>;

    /// Seeks to an absolute byte offset from the start of the source.
    ///
    /// Returns [`MediaError::UnsupportedFormat`] or [`MediaError::SeekOutOfBounds`]
    /// if seeking is not supported or the target is invalid.
    fn seek_to(&mut self, offset: u64) -> Result<u64>;

    /// Skips `count` bytes forward from the current position.
    fn skip(&mut self, count: u64) -> Result<()> {
        if count == 0 {
            return Ok(());
        }
        if self.is_seekable() {
            let pos = self.position()?;
            let target = pos.checked_add(count).ok_or(MediaError::SeekOutOfBounds {
                offset: u64::MAX,
                length: self.len(),
            })?;
            self.seek_to(target)?;
            return Ok(());
        }
        let mut remaining = count;
        let mut scratch = [0_u8; 4096];
        while remaining > 0 {
            let to_read = usize::try_from(remaining.min(scratch.len() as u64)).unwrap_or(4096);
            let n = self.read(&mut scratch[..to_read])?;
            if n == 0 {
                return Err(MediaError::UnexpectedEof);
            }
            remaining -= n as u64;
        }
        Ok(())
    }
}

/// Seekable media source backed by an OS file with buffered reading.
#[derive(Debug)]
pub struct FileSource {
    reader: BufReader<File>,
    length: u64,
}

impl FileSource {
    /// Opens a file at `path` for reading.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let file = File::open(path)?;
        let length = file.metadata()?.len();
        Ok(Self {
            reader: BufReader::new(file),
            length,
        })
    }
}

impl Read for FileSource {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.reader.read(buf)
    }
}

impl MediaSource for FileSource {
    fn is_seekable(&self) -> bool {
        true
    }

    fn len(&self) -> Option<u64> {
        Some(self.length)
    }

    fn position(&mut self) -> Result<u64> {
        Ok(self.reader.stream_position()?)
    }

    fn seek_to(&mut self, offset: u64) -> Result<u64> {
        if offset > self.length {
            return Err(MediaError::SeekOutOfBounds {
                offset,
                length: Some(self.length),
            });
        }
        Ok(self.reader.seek(SeekFrom::Start(offset))?)
    }
}

/// Seekable in-memory media source backed by a byte buffer.
#[derive(Debug, Clone)]
pub struct MemorySource<T = Vec<u8>> {
    cursor: Cursor<T>,
    length: u64,
}

impl MemorySource<Vec<u8>> {
    /// Creates a `MemorySource` taking ownership of `data`.
    pub fn from_vec(data: Vec<u8>) -> Self {
        let length = data.len() as u64;
        Self {
            cursor: Cursor::new(data),
            length,
        }
    }
}

impl<'a> MemorySource<&'a [u8]> {
    /// Creates a `MemorySource` borrowing an in-memory byte slice.
    pub fn from_slice(data: &'a [u8]) -> Self {
        let length = data.len() as u64;
        Self {
            cursor: Cursor::new(data),
            length,
        }
    }
}

impl<T: AsRef<[u8]>> Read for MemorySource<T> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.cursor.read(buf)
    }
}

impl<T: AsRef<[u8]> + Send> MediaSource for MemorySource<T> {
    fn is_seekable(&self) -> bool {
        true
    }

    fn len(&self) -> Option<u64> {
        Some(self.length)
    }

    fn position(&mut self) -> Result<u64> {
        Ok(self.cursor.position())
    }

    fn seek_to(&mut self, offset: u64) -> Result<u64> {
        if offset > self.length {
            return Err(MediaError::SeekOutOfBounds {
                offset,
                length: Some(self.length),
            });
        }
        Ok(self.cursor.seek(SeekFrom::Start(offset))?)
    }
}

/// Non-seekable, buffered streaming media source wrapping any [`Read`] + [`Send`] reader
/// (e.g., pipes, network streams, or standard input).
#[derive(Debug)]
pub struct StreamSource<R> {
    reader: BufReader<R>,
    bytes_read: u64,
}

impl<R: Read> StreamSource<R> {
    /// Creates a new buffered `StreamSource` starting at byte position 0.
    pub fn new(reader: R) -> Self {
        Self {
            reader: BufReader::new(reader),
            bytes_read: 0,
        }
    }

    /// Consumes the `StreamSource` and returns the inner `BufReader`.
    pub fn into_inner(self) -> BufReader<R> {
        self.reader
    }
}

impl<R: Read> Read for StreamSource<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.reader.read(buf)?;
        self.bytes_read = self.bytes_read.saturating_add(n as u64);
        Ok(n)
    }
}

impl<R: Read + Send> MediaSource for StreamSource<R> {
    fn is_seekable(&self) -> bool {
        false
    }

    fn len(&self) -> Option<u64> {
        None
    }

    fn position(&mut self) -> Result<u64> {
        Ok(self.bytes_read)
    }

    fn seek_to(&mut self, _offset: u64) -> Result<u64> {
        Err(MediaError::UnsupportedFormat(
            "stream source does not support seeking".to_owned(),
        ))
    }
}
