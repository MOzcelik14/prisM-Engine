//! Foundational types, timestamps, stream descriptors, and error definitions
//! for **prisM. Engine**.
//!
//! `media-core` has zero external runtime dependencies and serves as the shared
//! vocabulary across all other crates in the workspace.

pub mod codec;
pub mod error;
pub mod frame;
pub mod packet;
pub mod stream;
pub mod time;

pub use codec::{AudioParameters, CodecId, CodecParameters, MediaType, VideoParameters};
pub use error::{MediaError, Result};
pub use frame::{Frame, FrameInfo, FrameKind};
pub use packet::{Packet, PacketFlags};
pub use stream::{MediaInfo, Metadata, Stream, StreamId};
pub use time::{Rational, TimeBase, Timestamp};
