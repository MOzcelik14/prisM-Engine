//! Encoder trait for future native and hardware-backed encoding.

use media_core::{CodecId, Packet, Result};

use crate::decoder::DecodedFrame;

/// Stateful push/pull media encoder interface.
pub trait Encoder: Send {
    /// Returns the codec produced by this encoder instance.
    fn codec_id(&self) -> CodecId;

    /// Submits a raw frame for encoding.
    fn send_frame(&mut self, frame: &DecodedFrame) -> Result<()>;

    /// Attempts to retrieve the next encoded packet.
    ///
    /// Returns [`media_core::MediaError::NeedMoreData`] when more frames are
    /// required, or [`media_core::MediaError::EndOfStream`] after [`Encoder::flush`]
    /// has drained all buffered packets.
    fn receive_packet(&mut self) -> Result<Packet>;

    /// Flushes any delayed or buffered frames and finalizes the bitstream.
    fn flush(&mut self) -> Result<()>;
}
