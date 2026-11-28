//! Input/output abstractions, file and memory media sources, and bounded
//! byte-level readers for **prisM. Engine**.

pub mod reader;
pub mod source;

pub use reader::ByteReader;
pub use source::{FileSource, MediaSource, MemorySource};
