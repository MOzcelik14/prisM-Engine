//! H.264/AVC bitstream syntax, NAL unit parsing, and CABAC arithmetic decoding.

pub mod cabac;
pub mod nal;
pub mod pps;
pub mod slice;
pub mod sps;

pub use cabac::{CabacDecoder, ContextModel};
pub use nal::{
    AvccConfig, NalUnitHeader, NalUnitType, remove_emulation_prevention_bytes, split_annex_b_nalus,
    split_avcc_nalus,
};
pub use pps::PictureParameterSet;
pub use slice::{SliceHeader, SliceType};
pub use sps::SequenceParameterSet;
