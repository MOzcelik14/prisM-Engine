//! Shared error types for **prisM. Engine**.

use std::fmt;
use std::io;

use crate::codec::CodecId;
use crate::stream::StreamId;

/// Convenience result type used throughout prisM. Engine.
pub type Result<T> = std::result::Result<T, MediaError>;

/// Unified error type for media I/O, container parsing, and codec operations.
#[derive(Debug)]
pub enum MediaError {
    /// Underlying I/O failure.
    Io(io::Error),
    /// Input ended unexpectedly while parsing a structure or stream.
    UnexpectedEof,
    /// Malformed, corrupted, or spec-violating media data.
    InvalidData(String),
    /// Container or pixel/sample format is recognized or unrecognized, but unsupported.
    UnsupportedFormat(String),
    /// Requested codec is not supported by any registered backend.
    UnsupportedCodec(CodecId),
    /// Timestamp or time-base arithmetic overflow or invalid value.
    InvalidTimestamp(String),
    /// Frame dimensions are zero or exceed supported bounds.
    InvalidDimensions {
        /// Frame width in pixels.
        width: u32,
        /// Frame height in pixels.
        height: u32,
    },
    /// Provided output or staging buffer is smaller than required.
    BufferTooSmall {
        /// Minimum required size in bytes.
        expected: usize,
        /// Actual provided size in bytes.
        actual: usize,
    },
    /// Referenced stream identifier does not exist in the container.
    StreamNotFound(StreamId),
    /// Decoder or demuxer requires additional input data before producing output.
    NeedMoreData,
    /// End of stream reached cleanly; no further packets or frames are available.
    EndOfStream,
    /// Codec-level decoding or encoding failure.
    CodecError(String),
    /// Operation was aborted via a cooperative cancellation token.
    Cancelled,
    /// Seek target lies outside the valid bounds of the media source.
    SeekOutOfBounds {
        /// Requested byte offset.
        offset: u64,
        /// Known total length of the source, if available.
        length: Option<u64>,
    },
}

impl MediaError {
    /// Returns `true` for non-fatal flow-control states (`NeedMoreData`, `EndOfStream`).
    pub const fn is_recoverable(&self) -> bool {
        matches!(self, Self::NeedMoreData | Self::EndOfStream)
    }

    /// Returns `true` if this error indicates an unsupported codec, allowing callers
    /// to trigger a fallback backend cleanly.
    pub const fn is_unsupported_codec(&self) -> bool {
        matches!(self, Self::UnsupportedCodec(_))
    }

    /// Returns `true` if this error indicates an unsupported container format or codec.
    pub const fn is_unsupported(&self) -> bool {
        matches!(self, Self::UnsupportedCodec(_) | Self::UnsupportedFormat(_))
    }
}

impl fmt::Display for MediaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "I/O error: {err}"),
            Self::UnexpectedEof => write!(f, "unexpected end of input"),
            Self::InvalidData(msg) => write!(f, "invalid media data: {msg}"),
            Self::UnsupportedFormat(msg) => write!(f, "unsupported format: {msg}"),
            Self::UnsupportedCodec(codec) => write!(f, "unsupported codec: {codec}"),
            Self::InvalidTimestamp(msg) => write!(f, "invalid timestamp: {msg}"),
            Self::InvalidDimensions { width, height } => {
                write!(f, "invalid dimensions: {width}x{height}")
            }
            Self::BufferTooSmall { expected, actual } => {
                write!(
                    f,
                    "buffer too small: expected at least {expected} bytes, got {actual}"
                )
            }
            Self::StreamNotFound(id) => write!(f, "stream not found: {id}"),
            Self::NeedMoreData => write!(f, "more input data required"),
            Self::EndOfStream => write!(f, "end of stream"),
            Self::CodecError(msg) => write!(f, "codec error: {msg}"),
            Self::Cancelled => write!(f, "operation cancelled"),
            Self::SeekOutOfBounds { offset, length } => match length {
                Some(len) => write!(f, "seek offset {offset} out of bounds (length {len})"),
                None => write!(f, "seek offset {offset} out of bounds"),
            },
        }
    }
}

impl std::error::Error for MediaError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for MediaError {
    fn from(err: io::Error) -> Self {
        if err.kind() == io::ErrorKind::UnexpectedEof {
            Self::UnexpectedEof
        } else {
            Self::Io(err)
        }
    }
}
