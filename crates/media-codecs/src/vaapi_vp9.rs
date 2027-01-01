//! Linux VA-API hardware-accelerated VP9 Profile 0 decoder.
//!
//! Parses VP9 superframes and uncompressed frame headers per the VP9 Bitstream
//! Specification, populates `VADecPictureParameterBufferVP9` and
//! `VASliceParameterBufferVP9`, and decodes on Linux VA-API GPUs (e.g. Intel iHD).

#![allow(
    unsafe_code,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::struct_excessive_bools,
    clippy::similar_names,
    clippy::too_many_lines
)]

use std::collections::VecDeque;
use std::mem::{ManuallyDrop, size_of};

use media_core::{CodecId, CodecParameters, MediaError, Packet, Result, TimeBase};

use crate::decoder::{DecodedFrame, Decoder};
use crate::vaapi::{
    VA_BUFFER_PICTURE_PARAMETER, VA_BUFFER_SLICE_DATA, VA_BUFFER_SLICE_PARAMETER,
    VA_ENTRYPOINT_VLD, VA_INVALID_ID, VA_PROFILE_VP9_PROFILE0, VaApiConfig, VaApiContext,
    VaApiDisplay, VaApiSurfaces,
};

const SURFACE_POOL_SIZE: usize = 16;
const VA_SLICE_DATA_FLAG_ALL: u32 = 0;

// VP9 Specification Section 8.6.1 dequantization lookup tables (8-bit).
const DC_QLOOKUP: [i16; 256] = [
    4, 8, 8, 9, 10, 11, 12, 12, 13, 14, 15, 16, 17, 18, 19, 19, 20, 21, 22, 23, 24, 25, 26, 26, 27,
    28, 29, 30, 31, 32, 32, 33, 34, 35, 36, 37, 38, 38, 39, 40, 41, 42, 43, 43, 44, 45, 46, 47, 48,
    49, 49, 50, 51, 52, 53, 53, 54, 55, 56, 57, 57, 58, 59, 60, 61, 62, 62, 63, 64, 65, 66, 66, 67,
    68, 69, 70, 70, 71, 72, 73, 74, 74, 75, 76, 77, 78, 78, 79, 80, 81, 81, 82, 83, 84, 85, 85, 87,
    88, 90, 92, 93, 95, 96, 98, 99, 101, 102, 104, 105, 107, 108, 110, 111, 113, 114, 116, 117,
    118, 120, 121, 123, 125, 127, 129, 131, 134, 136, 138, 140, 142, 144, 146, 148, 150, 152, 154,
    156, 158, 161, 164, 166, 169, 172, 174, 177, 180, 182, 185, 187, 190, 192, 195, 199, 202, 205,
    208, 211, 214, 217, 220, 223, 226, 230, 233, 237, 240, 243, 247, 250, 253, 257, 261, 265, 269,
    272, 276, 280, 284, 288, 292, 296, 300, 304, 309, 313, 317, 322, 326, 330, 335, 340, 344, 349,
    354, 359, 364, 369, 374, 379, 384, 389, 395, 400, 406, 411, 417, 423, 429, 435, 441, 447, 454,
    461, 467, 475, 482, 489, 497, 505, 513, 522, 530, 539, 549, 559, 569, 579, 590, 602, 614, 626,
    640, 654, 668, 684, 700, 717, 736, 755, 775, 796, 819, 843, 869, 896, 925, 955, 988, 1022,
    1058, 1098, 1139, 1184, 1232, 1282, 1336,
];

const AC_QLOOKUP: [i16; 256] = [
    4, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30,
    31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52, 53, 54,
    55, 56, 57, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 69, 70, 71, 72, 73, 74, 75, 76, 77, 78,
    79, 80, 81, 82, 83, 84, 85, 86, 87, 88, 89, 90, 91, 92, 93, 94, 95, 96, 97, 98, 99, 100, 101,
    102, 104, 106, 108, 110, 112, 114, 116, 118, 120, 122, 124, 126, 128, 130, 132, 134, 136, 138,
    140, 142, 144, 146, 148, 150, 152, 155, 158, 161, 164, 167, 170, 173, 176, 179, 182, 185, 188,
    191, 194, 197, 200, 203, 207, 211, 215, 219, 223, 227, 231, 235, 239, 243, 247, 251, 255, 260,
    265, 270, 275, 280, 285, 290, 295, 300, 305, 311, 317, 323, 329, 335, 341, 347, 353, 359, 365,
    372, 379, 386, 393, 400, 407, 414, 421, 429, 437, 445, 453, 461, 469, 477, 486, 495, 504, 513,
    522, 532, 542, 552, 562, 572, 583, 594, 605, 616, 627, 639, 651, 663, 675, 688, 701, 714, 727,
    741, 755, 769, 784, 799, 814, 830, 846, 862, 879, 896, 914, 932, 950, 969, 988, 1008, 1028,
    1049, 1070, 1092, 1114, 1137, 1160, 1184, 1209, 1234, 1260, 1287, 1314, 1342, 1371, 1401, 1432,
    1464, 1497, 1531, 1566, 1602, 1639, 1677, 1717, 1758, 1800, 1844, 1889, 1936,
];

// ---------------------------------------------------------------------------
// Exact libva 1.20.0 C ABI structures for VP9
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy)]
struct VaDecPictureParameterBufferVp9 {
    frame_width: u16,
    frame_height: u16,
    reference_frames: [u32; 8],
    pic_fields: u32,
    filter_level: u8,
    sharpness_level: u8,
    log2_tile_rows: u8,
    log2_tile_columns: u8,
    frame_header_length_in_bytes: u8,
    first_partition_size: u16,
    mb_segment_tree_probs: [u8; 7],
    segment_pred_probs: [u8; 3],
    profile: u8,
    bit_depth: u8,
    va_reserved: [u32; 8],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct VaSegmentParameterVp9 {
    segment_flags: u16,
    filter_level: [[u8; 2]; 4],
    luma_ac_quant_scale: i16,
    luma_dc_quant_scale: i16,
    chroma_ac_quant_scale: i16,
    chroma_dc_quant_scale: i16,
    va_reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct VaSliceParameterBufferVp9 {
    slice_data_size: u32,
    slice_data_offset: u32,
    slice_data_flag: u32,
    seg_param: [VaSegmentParameterVp9; 8],
    va_reserved: [u32; 4],
}

const _: () = {
    assert!(size_of::<VaDecPictureParameterBufferVp9>() == 92);
    assert!(size_of::<VaSegmentParameterVp9>() == 36);
    assert!(size_of::<VaSliceParameterBufferVp9>() == 316);
};

// ---------------------------------------------------------------------------
// BitReader
// ---------------------------------------------------------------------------

struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
    const fn new(data: &'a [u8]) -> Self {
        Self { data, bit_pos: 0 }
    }

    const fn bit_pos(&self) -> usize {
        self.bit_pos
    }

    fn read_bit(&mut self) -> Result<u8> {
        let byte_idx = self.bit_pos / 8;
        let bit_idx = 7 - (self.bit_pos % 8);
        let byte = *self
            .data
            .get(byte_idx)
            .ok_or_else(|| MediaError::InvalidData("VP9 header truncated".into()))?;
        self.bit_pos += 1;
        Ok((byte >> bit_idx) & 1)
    }

    fn read_bits(&mut self, n: u32) -> Result<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            v = (v << 1) | u32::from(self.read_bit()?);
        }
        Ok(v)
    }

    fn read_signed(&mut self, n: u32) -> Result<i32> {
        let v = self.read_bits(n)? as i32;
        let sign = self.read_bit()?;
        Ok(if sign != 0 { -v } else { v })
    }

    fn skip_bits(&mut self, n: usize) -> Result<()> {
        let next = self
            .bit_pos
            .checked_add(n)
            .ok_or_else(|| MediaError::InvalidData("VP9 bit_pos overflow".into()))?;
        if next > self.data.len().saturating_mul(8) {
            return Err(MediaError::InvalidData("VP9 header truncated".into()));
        }
        self.bit_pos = next;
        Ok(())
    }

    fn byte_align(&mut self) {
        let rem = self.bit_pos % 8;
        if rem != 0 {
            self.bit_pos += 8 - rem;
        }
    }
}

// ---------------------------------------------------------------------------
// Superframe splitter
// ---------------------------------------------------------------------------

fn split_superframe(data: &[u8]) -> Vec<&[u8]> {
    if data.len() >= 2 {
        let marker = data[data.len() - 1];
        if (marker & 0xE0) == 0xC0 {
            let bytes_per_frame = usize::from((marker >> 3) & 0x03) + 1;
            let frames_in_superframe = usize::from(marker & 0x07) + 1;
            let index_size = 2 + frames_in_superframe * bytes_per_frame;
            if data.len() >= index_size && data[data.len() - index_size] == marker {
                let mut frames = Vec::with_capacity(frames_in_superframe);
                let mut offset = 0usize;
                let idx_start = data.len() - index_size + 1;
                let mut ok = true;
                for i in 0..frames_in_superframe {
                    let mut frame_size = 0usize;
                    for j in 0..bytes_per_frame {
                        frame_size |=
                            usize::from(data[idx_start + i * bytes_per_frame + j]) << (j * 8);
                    }
                    if offset + frame_size > data.len() - index_size {
                        ok = false;
                        break;
                    }
                    frames.push(&data[offset..offset + frame_size]);
                    offset += frame_size;
                }
                if ok && !frames.is_empty() {
                    return frames;
                }
            }
        }
    }
    vec![data]
}

// ---------------------------------------------------------------------------
// VP9 uncompressed header parser
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct Vp9SegState {
    enabled: bool,
    update_map: bool,
    temporal_update: bool,
    abs_delta: bool,
    tree_probs: [u8; 7],
    pred_probs: [u8; 3],
    feature_enabled: [[bool; 4]; 8],
    feature_data: [[i16; 4]; 8],
}

#[derive(Clone)]
struct Vp9FrameHeader {
    profile: u8,
    bit_depth: u8,
    subsampling_x: u8,
    subsampling_y: u8,
    frame_type: u8, // 0=key, 1=inter
    show_frame: bool,
    error_resilient_mode: bool,
    intra_only: bool,
    reset_frame_context: u8,
    refresh_frame_flags: u8,
    frame_context_idx: u8,
    ref_frame_idx: [u8; 3],
    ref_frame_sign_bias: [u8; 3],
    allow_high_precision_mv: bool,
    interp_filter: u8,
    refresh_frame_context: bool,
    frame_parallel_decoding_mode: bool,
    frame_width: u16,
    frame_height: u16,
    base_q_idx: i16,
    delta_q_y_dc: i16,
    delta_q_uv_dc: i16,
    delta_q_uv_ac: i16,
    lossless: bool,
    filter_level: u8,
    sharpness_level: u8,
    lf_delta_enabled: bool,
    lf_ref_deltas: [i8; 4],
    lf_mode_deltas: [i8; 2],
    log2_tile_cols: u8,
    log2_tile_rows: u8,
    header_size_bytes: u8,
    first_partition_size: u16,
    show_existing_frame: Option<u8>,
}

fn read_delta_q(br: &mut BitReader<'_>) -> Result<i16> {
    if br.read_bit()? != 0 {
        Ok(br.read_signed(4)? as i16)
    } else {
        Ok(0)
    }
}

fn calc_min_max_log2_tile_cols(sb64_cols: u32) -> (u8, u8) {
    let mut max_log2 = 0u8;
    while (64u32 << max_log2) < sb64_cols && max_log2 < 6 {
        max_log2 += 1;
    }
    let mut min_log2 = 0u8;
    while (64u32 << min_log2) < sb64_cols {
        min_log2 += 1;
    }
    (min_log2.saturating_sub(6), max_log2)
}

fn parse_vp9_header(
    data: &[u8],
    prev_w: u16,
    prev_h: u16,
    lf_ref_deltas: &mut [i8; 4],
    lf_mode_deltas: &mut [i8; 2],
    seg: &mut Vp9SegState,
) -> Result<Vp9FrameHeader> {
    let mut br = BitReader::new(data);
    let marker = br.read_bits(2)?;
    if marker != 2 {
        return Err(MediaError::InvalidData("invalid VP9 frame marker".into()));
    }
    let profile_low = br.read_bit()?;
    let profile_high = br.read_bit()?;
    let profile = (profile_high << 1) | profile_low;
    if profile == 3 {
        let _reserved = br.read_bit()?;
    }
    let show_existing = br.read_bit()? != 0;
    if show_existing {
        let idx = br.read_bits(3)? as u8;
        return Ok(Vp9FrameHeader {
            profile,
            bit_depth: 8,
            subsampling_x: 1,
            subsampling_y: 1,
            frame_type: 1,
            show_frame: true,
            error_resilient_mode: false,
            intra_only: false,
            reset_frame_context: 0,
            refresh_frame_flags: 0,
            frame_context_idx: 0,
            ref_frame_idx: [0; 3],
            ref_frame_sign_bias: [0; 3],
            allow_high_precision_mv: false,
            interp_filter: 0,
            refresh_frame_context: false,
            frame_parallel_decoding_mode: false,
            frame_width: prev_w,
            frame_height: prev_h,
            base_q_idx: 0,
            delta_q_y_dc: 0,
            delta_q_uv_dc: 0,
            delta_q_uv_ac: 0,
            lossless: false,
            filter_level: 0,
            sharpness_level: 0,
            lf_delta_enabled: false,
            lf_ref_deltas: *lf_ref_deltas,
            lf_mode_deltas: *lf_mode_deltas,
            log2_tile_cols: 0,
            log2_tile_rows: 0,
            header_size_bytes: 0,
            first_partition_size: 0,
            show_existing_frame: Some(idx),
        });
    }

    let frame_type = br.read_bit()?;
    let show_frame = br.read_bit()? != 0;
    let error_resilient_mode = br.read_bit()? != 0;

    let mut bit_depth = 8u8;
    let mut subsampling_x = 1u8;
    let mut subsampling_y = 1u8;
    let mut intra_only = false;
    let mut reset_frame_context = 0u8;
    let mut refresh_frame_flags = 0xFFu8;
    let mut frame_width = prev_w;
    let mut frame_height = prev_h;
    let mut ref_frame_idx = [0u8; 3];
    let mut ref_frame_sign_bias = [0u8; 3];
    let mut allow_high_precision_mv = false;
    let mut interp_filter = 0u8;

    if frame_type == 0 {
        // Key frame
        let sync = br.read_bits(24)?;
        if sync != 0x0049_8342 {
            return Err(MediaError::InvalidData("invalid VP9 sync code".into()));
        }
        if profile >= 2 {
            bit_depth = if br.read_bit()? != 0 { 12 } else { 10 };
        }
        let color_space = br.read_bits(3)?;
        if color_space != 7 {
            let _color_range = br.read_bit()?;
            if profile == 1 || profile == 3 {
                subsampling_x = br.read_bit()?;
                subsampling_y = br.read_bit()?;
                let _reserved = br.read_bit()?;
            }
        } else if profile == 1 || profile == 3 {
            subsampling_x = 0;
            subsampling_y = 0;
            let _reserved = br.read_bit()?;
        }
        frame_width = (br.read_bits(16)? + 1) as u16;
        frame_height = (br.read_bits(16)? + 1) as u16;
        if br.read_bit()? != 0 {
            br.skip_bits(32)?; // render size
        }
        *lf_ref_deltas = [1, 0, -1, -1];
        *lf_mode_deltas = [0, 0];
        seg.enabled = false;
        seg.update_map = false;
        seg.temporal_update = false;
        seg.feature_enabled = [[false; 4]; 8];
        seg.feature_data = [[0; 4]; 8];
    } else {
        intra_only = if show_frame {
            false
        } else {
            br.read_bit()? != 0
        };
        reset_frame_context = if error_resilient_mode {
            0
        } else {
            br.read_bits(2)? as u8
        };
        if intra_only {
            let sync = br.read_bits(24)?;
            if sync != 0x0049_8342 {
                return Err(MediaError::InvalidData("invalid VP9 intra sync".into()));
            }
            if profile > 0 {
                if profile >= 2 {
                    bit_depth = if br.read_bit()? != 0 { 12 } else { 10 };
                }
                let color_space = br.read_bits(3)?;
                if color_space == 7 {
                    subsampling_x = 0;
                    subsampling_y = 0;
                    if profile == 1 || profile == 3 {
                        let _reserved = br.read_bit()?;
                    }
                } else {
                    let _color_range = br.read_bit()?;
                    if profile == 1 || profile == 3 {
                        subsampling_x = br.read_bit()?;
                        subsampling_y = br.read_bit()?;
                        let _reserved = br.read_bit()?;
                    }
                }
            }
            refresh_frame_flags = br.read_bits(8)? as u8;
            frame_width = (br.read_bits(16)? + 1) as u16;
            frame_height = (br.read_bits(16)? + 1) as u16;
            if br.read_bit()? != 0 {
                br.skip_bits(32)?;
            }
        } else {
            refresh_frame_flags = br.read_bits(8)? as u8;
            for i in 0..3 {
                ref_frame_idx[i] = br.read_bits(3)? as u8;
                ref_frame_sign_bias[i] = br.read_bit()?;
            }
            let mut found_ref = false;
            for _ in 0..3 {
                if br.read_bit()? != 0 {
                    found_ref = true;
                    break;
                }
            }
            if !found_ref {
                frame_width = (br.read_bits(16)? + 1) as u16;
                frame_height = (br.read_bits(16)? + 1) as u16;
            }
            if br.read_bit()? != 0 {
                br.skip_bits(32)?;
            }
            allow_high_precision_mv = br.read_bit()? != 0;
            let is_filter_switchable = br.read_bit()? != 0;
            interp_filter = if is_filter_switchable {
                4 // SWITCHABLE
            } else {
                br.read_bits(2)? as u8
            };
        }
    }

    let refresh_frame_context = if error_resilient_mode {
        false
    } else {
        br.read_bit()? != 0
    };
    let frame_parallel_decoding_mode = if error_resilient_mode {
        true
    } else {
        br.read_bit()? != 0
    };
    let frame_context_idx = br.read_bits(2)? as u8;
    if frame_type == 0 || intra_only || error_resilient_mode {
        *lf_ref_deltas = [1, 0, -1, -1];
        *lf_mode_deltas = [0, 0];
    }

    // loop_filter_params()
    let filter_level = br.read_bits(6)? as u8;
    let sharpness_level = br.read_bits(3)? as u8;
    let lf_delta_enabled = br.read_bit()? != 0;
    if lf_delta_enabled && br.read_bit()? != 0 {
        for delta in lf_ref_deltas.iter_mut() {
            if br.read_bit()? != 0 {
                *delta = br.read_signed(6)? as i8;
            }
        }
        for delta in lf_mode_deltas.iter_mut() {
            if br.read_bit()? != 0 {
                *delta = br.read_signed(6)? as i8;
            }
        }
    }

    // quantization_params()
    let base_q_idx = br.read_bits(8)? as i16;
    let delta_q_y_dc = read_delta_q(&mut br)?;
    let delta_q_uv_dc = read_delta_q(&mut br)?;
    let delta_q_uv_ac = read_delta_q(&mut br)?;
    let lossless = base_q_idx == 0 && delta_q_y_dc == 0 && delta_q_uv_dc == 0 && delta_q_uv_ac == 0;

    // segmentation_params()
    let seg_enabled = br.read_bit()? != 0;
    seg.enabled = seg_enabled;
    seg.update_map = false;
    seg.temporal_update = false;
    if seg_enabled {
        seg.update_map = br.read_bit()? != 0;
        if seg.update_map {
            for p in &mut seg.tree_probs {
                *p = if br.read_bit()? != 0 {
                    br.read_bits(8)? as u8
                } else {
                    255
                };
            }
            seg.temporal_update = br.read_bit()? != 0;
            if seg.temporal_update {
                for p in &mut seg.pred_probs {
                    *p = if br.read_bit()? != 0 {
                        br.read_bits(8)? as u8
                    } else {
                        255
                    };
                }
            } else {
                seg.pred_probs = [255; 3];
            }
        }
        if br.read_bit()? != 0 {
            seg.abs_delta = br.read_bit()? != 0;
            let bits_table = [8u32, 6, 2, 0];
            let signed_table = [true, true, false, false];
            for s in 0..8 {
                for f in 0..4 {
                    if br.read_bit()? != 0 {
                        seg.feature_enabled[s][f] = true;
                        let nbits = bits_table[f];
                        let val = if nbits == 0 {
                            0
                        } else if signed_table[f] {
                            br.read_signed(nbits)? as i16
                        } else {
                            br.read_bits(nbits)? as i16
                        };
                        seg.feature_data[s][f] = val;
                    } else {
                        seg.feature_enabled[s][f] = false;
                        seg.feature_data[s][f] = 0;
                    }
                }
            }
        }
    }

    // tile_info()
    let sb64_cols = u32::from(frame_width).div_ceil(64);
    let (min_tile_cols, max_tile_cols) = calc_min_max_log2_tile_cols(sb64_cols);
    let mut log2_tile_cols = min_tile_cols;
    while log2_tile_cols < max_tile_cols && br.read_bit()? != 0 {
        log2_tile_cols += 1;
    }
    let mut log2_tile_rows = 0u8;
    if br.read_bit()? != 0 {
        log2_tile_rows = if br.read_bit()? != 0 { 2 } else { 1 };
    }

    let first_partition_size = br.read_bits(16)? as u16;
    br.byte_align();
    let header_size_bytes = (br.bit_pos() / 8) as u8;

    Ok(Vp9FrameHeader {
        profile,
        bit_depth,
        subsampling_x,
        subsampling_y,
        frame_type,
        show_frame,
        error_resilient_mode,
        intra_only,
        reset_frame_context,
        refresh_frame_flags,
        frame_context_idx,
        ref_frame_idx,
        ref_frame_sign_bias,
        allow_high_precision_mv,
        interp_filter,
        refresh_frame_context,
        frame_parallel_decoding_mode,
        frame_width,
        frame_height,
        base_q_idx,
        delta_q_y_dc,
        delta_q_uv_dc,
        delta_q_uv_ac,
        lossless,
        filter_level,
        sharpness_level,
        lf_delta_enabled,
        lf_ref_deltas: *lf_ref_deltas,
        lf_mode_deltas: *lf_mode_deltas,
        log2_tile_cols,
        log2_tile_rows,
        header_size_bytes,
        first_partition_size,
        show_existing_frame: None,
    })
}

fn build_seg_params(hdr: &Vp9FrameHeader, seg: &Vp9SegState) -> [VaSegmentParameterVp9; 8] {
    let mut out = [VaSegmentParameterVp9::default(); 8];
    let count = if seg.enabled { 8 } else { 1 };
    for (s, slot) in out.iter_mut().take(count).enumerate() {
        let mut q_idx = hdr.base_q_idx;
        let mut lf_level = i32::from(hdr.filter_level);
        if seg.enabled {
            if seg.feature_enabled[s][0] {
                q_idx = if seg.abs_delta {
                    seg.feature_data[s][0]
                } else {
                    hdr.base_q_idx + seg.feature_data[s][0]
                };
            }
            if seg.feature_enabled[s][1] {
                lf_level = if seg.abs_delta {
                    i32::from(seg.feature_data[s][1])
                } else {
                    lf_level + i32::from(seg.feature_data[s][1])
                };
            }
            let ref_en = u16::from(seg.feature_enabled[s][2]);
            let ref_val = (seg.feature_data[s][2] as u16) & 0x03;
            let skip_en = u16::from(seg.feature_enabled[s][3]);
            slot.segment_flags = ref_en | (ref_val << 1) | (skip_en << 3);
        }
        let clamp_q = |q: i16| q.clamp(0, 255) as usize;
        slot.luma_dc_quant_scale = DC_QLOOKUP[clamp_q(q_idx + hdr.delta_q_y_dc)];
        slot.luma_ac_quant_scale = AC_QLOOKUP[clamp_q(q_idx)];
        slot.chroma_dc_quant_scale = DC_QLOOKUP[clamp_q(q_idx + hdr.delta_q_uv_dc)];
        slot.chroma_ac_quant_scale = AC_QLOOKUP[clamp_q(q_idx + hdr.delta_q_uv_ac)];

        let base_lf = lf_level.clamp(0, 63);
        let scale = if base_lf >= 32 { 2 } else { 1 };
        let n_shift = (base_lf >> 5) as usize;
        let _ = (scale, n_shift);
        for (r, ref_row) in slot.filter_level.iter_mut().enumerate() {
            for (m, val) in ref_row.iter_mut().enumerate() {
                let mut l = base_lf;
                if hdr.lf_delta_enabled {
                    let shift = i32::from(base_lf >= 32);
                    l += i32::from(hdr.lf_ref_deltas[r]) << shift;
                    if r != 0 {
                        l += i32::from(hdr.lf_mode_deltas[m]) << shift;
                    }
                }
                *val = l.clamp(0, 63) as u8;
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// VA-API VP9 GPU pipeline & decoder
// ---------------------------------------------------------------------------

struct Vp9GpuPipeline {
    width: u32,
    height: u32,
    context: ManuallyDrop<VaApiContext<'static>>,
    surfaces: ManuallyDrop<VaApiSurfaces<'static>>,
    config: ManuallyDrop<VaApiConfig<'static>>,
    display: *mut VaApiDisplay,
}

unsafe impl Send for Vp9GpuPipeline {}

impl Drop for Vp9GpuPipeline {
    fn drop(&mut self) {
        unsafe {
            ManuallyDrop::drop(&mut self.context);
            ManuallyDrop::drop(&mut self.surfaces);
            ManuallyDrop::drop(&mut self.config);
            drop(Box::from_raw(self.display));
        }
    }
}

impl Vp9GpuPipeline {
    fn new(width: u32, height: u32) -> Result<Self> {
        let dpy_ptr = Box::into_raw(Box::new(VaApiDisplay::open_default()?));
        let dpy_ref: &'static VaApiDisplay = unsafe { &*dpy_ptr };
        let config = dpy_ref.create_config(VA_PROFILE_VP9_PROFILE0, VA_ENTRYPOINT_VLD)?;
        let surfaces = dpy_ref.create_surfaces(width, height, SURFACE_POOL_SIZE)?;
        let context = VaApiContext::new(dpy_ref, &config, width, height, &surfaces)?;
        Ok(Self {
            width,
            height,
            context: ManuallyDrop::new(context),
            surfaces: ManuallyDrop::new(surfaces),
            config: ManuallyDrop::new(config),
            display: dpy_ptr,
        })
    }
}

/// Hardware-accelerated Linux VA-API VP9 Profile 0 [`Decoder`].
pub struct VaApiVp9Decoder {
    gpu: Option<Vp9GpuPipeline>,
    ref_surfaces: [u32; 8],
    next_surface: usize,
    width: u16,
    height: u16,
    lf_ref_deltas: [i8; 4],
    lf_mode_deltas: [i8; 2],
    seg: Vp9SegState,
    pending_frames: VecDeque<DecodedFrame>,
}

impl VaApiVp9Decoder {
    /// Creates a new VA-API VP9 decoder from container [`CodecParameters`].
    pub fn new(_params: &CodecParameters) -> Result<Self> {
        Ok(Self {
            gpu: None,
            ref_surfaces: [VA_INVALID_ID; 8],
            next_surface: 0,
            width: 0,
            height: 0,
            lf_ref_deltas: [1, 0, -1, -1],
            lf_mode_deltas: [0, 0],
            seg: Vp9SegState::default(),
            pending_frames: VecDeque::new(),
        })
    }

    fn ensure_gpu(&mut self, w: u32, h: u32) -> Result<&Vp9GpuPipeline> {
        let need_recreate = match &self.gpu {
            Some(g) => g.width != w || g.height != h,
            None => true,
        };
        if need_recreate {
            self.gpu = Some(Vp9GpuPipeline::new(w, h)?);
            self.ref_surfaces = [VA_INVALID_ID; 8];
            self.next_surface = 0;
        }
        self.gpu
            .as_ref()
            .ok_or_else(|| MediaError::CodecError("VA-API VP9 pipeline unavailable".into()))
    }

    fn decode_one_frame(&mut self, raw: &[u8], pts: Option<i64>, tb: TimeBase) -> Result<()> {
        let hdr = parse_vp9_header(
            raw,
            self.width,
            self.height,
            &mut self.lf_ref_deltas,
            &mut self.lf_mode_deltas,
            &mut self.seg,
        )?;
        if let Some(existing_idx) = hdr.show_existing_frame {
            let sid = self.ref_surfaces[usize::from(existing_idx) & 7];
            if sid != VA_INVALID_ID
                && let Some(gpu) = &self.gpu
            {
                let image = gpu.context.derive_image(sid)?;
                let mut vf = image.read_yuv420p(tb)?;
                vf.info.pts = pts;
                self.pending_frames.push_back(DecodedFrame::Video(vf));
            }
            return Ok(());
        }

        self.width = hdr.frame_width;
        self.height = hdr.frame_height;
        let w = u32::from(hdr.frame_width);
        let h = u32::from(hdr.frame_height);
        self.ensure_gpu(w, h)?;
        let surface_idx = self.next_surface % SURFACE_POOL_SIZE;
        self.next_surface = self.next_surface.wrapping_add(1);
        let ref_snapshot = self.ref_surfaces;
        let seg_params = build_seg_params(&hdr, &self.seg);
        let seg_enabled = self.seg.enabled;
        let seg_temporal_update = self.seg.temporal_update;
        let seg_update_map = self.seg.update_map;
        let seg_tree_probs = self.seg.tree_probs;
        let seg_pred_probs = self.seg.pred_probs;

        let (surface_id, maybe_vf) = {
            let gpu = self
                .gpu
                .as_ref()
                .ok_or_else(|| MediaError::CodecError("VA-API VP9 pipeline unavailable".into()))?;
            let surface_id = gpu.surfaces.ids()[surface_idx];
            let mut pic_refs = ref_snapshot;
            if hdr.frame_type == 0 {
                pic_refs.fill(surface_id);
            } else {
                for slot in &mut pic_refs {
                    if *slot == VA_INVALID_ID {
                        *slot = surface_id;
                    }
                }
            }

            let pic_fields = u32::from(hdr.subsampling_x & 1)
                | (u32::from(hdr.subsampling_y & 1) << 1)
                | (u32::from(hdr.frame_type & 1) << 2)
                | (u32::from(hdr.show_frame) << 3)
                | (u32::from(hdr.error_resilient_mode) << 4)
                | (u32::from(hdr.intra_only) << 5)
                | (u32::from(hdr.allow_high_precision_mv) << 6)
                | (u32::from(hdr.interp_filter & 0x07) << 7)
                | (u32::from(hdr.frame_parallel_decoding_mode) << 10)
                | (u32::from(hdr.reset_frame_context & 0x03) << 11)
                | (u32::from(hdr.refresh_frame_context) << 13)
                | (u32::from(hdr.frame_context_idx & 0x03) << 14)
                | (u32::from(seg_enabled) << 16)
                | (u32::from(seg_temporal_update) << 17)
                | (u32::from(seg_update_map) << 18)
                | (u32::from(hdr.ref_frame_idx[0] & 0x07) << 19)
                | (u32::from(hdr.ref_frame_sign_bias[0] & 1) << 22)
                | (u32::from(hdr.ref_frame_idx[1] & 0x07) << 23)
                | (u32::from(hdr.ref_frame_sign_bias[1] & 1) << 26)
                | (u32::from(hdr.ref_frame_idx[2] & 0x07) << 27)
                | (u32::from(hdr.ref_frame_sign_bias[2] & 1) << 30)
                | (u32::from(hdr.lossless) << 31);

            let pic = VaDecPictureParameterBufferVp9 {
                frame_width: hdr.frame_width,
                frame_height: hdr.frame_height,
                reference_frames: pic_refs,
                pic_fields,
                filter_level: hdr.filter_level,
                sharpness_level: hdr.sharpness_level,
                log2_tile_rows: hdr.log2_tile_rows,
                log2_tile_columns: hdr.log2_tile_cols,
                frame_header_length_in_bytes: hdr.header_size_bytes,
                first_partition_size: hdr.first_partition_size,
                mb_segment_tree_probs: seg_tree_probs,
                segment_pred_probs: seg_pred_probs,
                profile: hdr.profile,
                bit_depth: hdr.bit_depth,
                va_reserved: [0; 8],
            };

            let slice = VaSliceParameterBufferVp9 {
                slice_data_size: raw.len() as u32,
                slice_data_offset: 0,
                slice_data_flag: VA_SLICE_DATA_FLAG_ALL,
                seg_param: seg_params,
                va_reserved: [0; 4],
            };

            let pic_bytes = unsafe {
                std::slice::from_raw_parts(
                    std::ptr::from_ref(&pic).cast::<u8>(),
                    size_of::<VaDecPictureParameterBufferVp9>(),
                )
            };
            let slice_bytes = unsafe {
                std::slice::from_raw_parts(
                    std::ptr::from_ref(&slice).cast::<u8>(),
                    size_of::<VaSliceParameterBufferVp9>(),
                )
            };

            let pic_buf = gpu.context.create_buffer(
                VA_BUFFER_PICTURE_PARAMETER,
                pic_bytes.len(),
                1,
                pic_bytes,
            )?;
            let slice_buf = gpu.context.create_buffer(
                VA_BUFFER_SLICE_PARAMETER,
                slice_bytes.len(),
                1,
                slice_bytes,
            )?;
            let data_buf = gpu
                .context
                .create_buffer(VA_BUFFER_SLICE_DATA, raw.len(), 1, raw)?;

            let mut buf_ids = [pic_buf.raw_id(), slice_buf.raw_id(), data_buf.raw_id()];
            gpu.context.begin_picture(surface_id)?;
            gpu.context.render_buffers(&mut buf_ids)?;
            gpu.context.end_picture()?;
            gpu.context.sync_surface(surface_id)?;

            let vf = if hdr.show_frame {
                let image = gpu.context.derive_image(surface_id)?;
                let mut frame = image.read_yuv420p(tb)?;
                if w > 0 && h > 0 && (frame.width > w || frame.height > h) {
                    frame = crate::vaapi_h264::crop_yuv420p(
                        &frame,
                        w.min(frame.width),
                        h.min(frame.height),
                    )?;
                }
                frame.info.pts = pts;
                frame.info.is_keyframe = hdr.frame_type == 0;
                Some(frame)
            } else {
                None
            };
            (surface_id, vf)
        };

        for (bit, slot) in self.ref_surfaces.iter_mut().enumerate() {
            if (hdr.refresh_frame_flags & (1u8 << bit)) != 0 {
                *slot = surface_id;
            }
        }
        if let Some(vf) = maybe_vf {
            self.pending_frames.push_back(DecodedFrame::Video(vf));
        }
        Ok(())
    }
}

impl Decoder for VaApiVp9Decoder {
    fn codec_id(&self) -> CodecId {
        CodecId::Vp9
    }

    fn send_packet(&mut self, packet: &Packet) -> Result<()> {
        if packet.data.is_empty() {
            return Ok(());
        }
        for frame in split_superframe(&packet.data) {
            if !frame.is_empty() {
                self.decode_one_frame(frame, packet.pts, packet.time_base)?;
            }
        }
        Ok(())
    }

    fn receive_frame(&mut self) -> Result<DecodedFrame> {
        self.pending_frames
            .pop_front()
            .ok_or(MediaError::NeedMoreData)
    }

    fn flush(&mut self) -> Result<()> {
        Ok(())
    }

    fn reset(&mut self) {
        self.pending_frames.clear();
        self.ref_surfaces = [VA_INVALID_ID; 8];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vp9_abi_struct_sizes_match_libva() {
        assert_eq!(size_of::<VaDecPictureParameterBufferVp9>(), 92);
        assert_eq!(size_of::<VaSegmentParameterVp9>(), 36);
        assert_eq!(size_of::<VaSliceParameterBufferVp9>(), 316);
    }
}
