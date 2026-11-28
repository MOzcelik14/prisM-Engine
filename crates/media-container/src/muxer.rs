//! Muxer trait for container writing.

use media_core::{Packet, Result, Stream, StreamId};

/// Interface implemented by container muxers.
pub trait Muxer: Send {
    /// Returns the short canonical name of the container format.
    fn format_name(&self) -> &str;

    /// Registers an elementary stream with the muxer before writing headers.
    fn add_stream(&mut self, stream: &Stream) -> Result<StreamId>;

    /// Writes the container header after all streams have been added.
    fn write_header(&mut self) -> Result<()>;

    /// Writes a compressed packet into the container.
    fn write_packet(&mut self, packet: &Packet) -> Result<()>;

    /// Finalizes the container (e.g., writing index/moov tables) and flushes output.
    fn finalize(&mut self) -> Result<()>;
}
