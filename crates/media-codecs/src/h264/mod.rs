//! H.264/AVC bitstream syntax, NAL unit parsing, and CABAC arithmetic decoding.

pub mod cabac;
pub mod cabac_mb;
pub mod cabac_tables;
pub mod cavlc;
pub mod cavlc_tables;
pub mod deblock;
pub mod decoder;
pub mod dpb;
pub mod encoder;
pub mod inter;
pub mod intra;
pub mod macroblock;
pub mod nal;
pub mod pps;
pub mod scaling;
pub mod slice;
pub mod sps;
pub mod transform;

pub use cabac::{CabacDecoder, ContextModel};
pub use cavlc::{ZIGZAG_4X4, decode_cavlc_block};
pub use deblock::deblock_frame;
pub use decoder::{H264Decoder, register_builtin_decoders};
pub use dpb::{DecodedPictureBuffer, ReferenceFrame};
pub use encoder::{H264Encoder, H264EncoderConfig};
pub use inter::{mc_chroma_block, mc_luma_block};
pub use intra::{
    Intra4x4Mode, Intra4x4Neighbors, Intra8x8Neighbors, Intra16x16Mode, Intra16x16Neighbors,
    IntraChromaMode, predict_intra_4x4, predict_intra_8x8, predict_intra_8x8_chroma,
    predict_intra_16x16,
};
pub use nal::{
    AvccConfig, NalUnitHeader, NalUnitType, remove_emulation_prevention_bytes, split_annex_b_nalus,
    split_avcc_nalus,
};
pub use pps::PictureParameterSet;
pub use scaling::ScalingLists;
pub use slice::{SliceHeader, SliceType};
pub use sps::SequenceParameterSet;
pub use transform::{
    ZIGZAG_8X8, dequant_4x4, dequant_4x4_scaled, dequant_8x8, dequant_8x8_scaled,
    dequant_chroma_dc_scaled, dequant_luma_dc_scaled, hadamard_2x2, hadamard_4x4, idct_4x4,
    idct_8x8,
};
