//! Input/output abstractions, file and memory media sources, and bounded
//! byte-level readers for **prisM. Engine**.

pub mod bitstream;
pub mod reader;
pub mod source;

pub use bitstream::BitReader;
pub use reader::ByteReader;
pub use source::{FileSource, MediaSource, MemorySource, StreamSource};
