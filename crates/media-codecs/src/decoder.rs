//! Decoder trait and decoded output representation.

use media_audio::AudioFrame;
use media_core::{CodecId, Packet, Result};
use media_video::VideoFrame;

/// Unified decoded frame produced by a [`Decoder`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodedFrame {
    /// Decoded video frame.
    Video(VideoFrame),
    /// Decoded audio frame.
    Audio(AudioFrame),
}

/// Stateful push/pull media decoder interface.
///
/// The push/pull model (`send_packet` / `receive_frame`) naturally accommodates
/// codecs with frame reordering or multi-frame buffering such as H.264 DPB.
pub trait Decoder: Send {
    /// Returns the codec handled by this decoder instance.
    fn codec_id(&self) -> CodecId;

    /// Submits a compressed packet for decoding.
    fn send_packet(&mut self, packet: &Packet) -> Result<()>;

    /// Attempts to retrieve the next decoded frame.
    ///
    /// Returns [`media_core::MediaError::NeedMoreData`] when more packets are
    /// required, or [`media_core::MediaError::EndOfStream`] after [`Decoder::flush`]
    /// has drained all buffered frames.
    fn receive_frame(&mut self) -> Result<DecodedFrame>;

    /// Signals that no more packets will be sent; buffered frames should be drained.
    fn flush(&mut self) -> Result<()>;

    /// Resets internal decoder state (for example, after a container seek).
    fn reset(&mut self);
}
