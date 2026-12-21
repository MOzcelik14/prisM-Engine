//! Linux VA-API hardware-accelerated HEVC (H.265) decoder (long slice format).
//!
//! Parses `hvcC` / Annex B NAL units (VPS/SPS/PPS and slice segment headers),
//! drives libva `VAProfileHEVCMain` / `VAProfileHEVCMain10` via `VaApiDisplay`,
//! and converts decoded NV12 surfaces into `VideoFrame` (`Yuv420p`).

#![allow(
    unsafe_code,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::struct_excessive_bools,
    clippy::similar_names,
    clippy::too_many_lines
)]

use std::collections::{HashMap, VecDeque};
use std::mem::{ManuallyDrop, size_of};

use media_core::{CodecId, CodecParameters, MediaError, Packet, Result, TimeBase};
use media_video::VideoFrame;

use crate::decoder::{DecodedFrame, Decoder};
use crate::vaapi::{
    VA_BUFFER_PICTURE_PARAMETER, VA_BUFFER_SLICE_DATA, VA_BUFFER_SLICE_PARAMETER,
    VA_ENTRYPOINT_VLD, VA_INVALID_ID, VA_PROFILE_HEVC_MAIN, VA_PROFILE_HEVC_MAIN10, VaApiConfig,
    VaApiContext, VaApiDisplay, VaApiSurfaces,
};

const SURFACE_POOL_SIZE: usize = 16;
const REORDER_DEPTH: usize = 4;

const VA_PICTURE_HEVC_INVALID: u32 = 0x0000_0001;
const VA_PICTURE_HEVC_RPS_ST_CURR_BEFORE: u32 = 0x0000_0010;
const VA_PICTURE_HEVC_RPS_ST_CURR_AFTER: u32 = 0x0000_0020;
const VA_SLICE_DATA_FLAG_ALL: u32 = 0;

// HEVC NAL unit types (ITU-T H.265 Table 7-1)
const NAL_TRAIL_N: u8 = 0;
const NAL_RASL_R: u8 = 9;
const NAL_BLA_W_LP: u8 = 16;
const NAL_BLA_N_LP: u8 = 18;
const NAL_IDR_W_RADL: u8 = 19;
const NAL_IDR_N_LP: u8 = 20;
const NAL_CRA_NUT: u8 = 21;
const NAL_SPS: u8 = 33;
const NAL_PPS: u8 = 34;

// ---------------------------------------------------------------------------
// Exact libva 1.20.0 C ABI structures for HEVC long-format decoding
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy)]
struct VaPictureHevc {
    picture_id: u32,
    pic_order_cnt: i32,
    flags: u32,
    va_reserved: [u32; 4],
}

impl Default for VaPictureHevc {
    fn default() -> Self {
        Self {
            picture_id: VA_INVALID_ID,
            pic_order_cnt: 0,
            flags: VA_PICTURE_HEVC_INVALID,
            va_reserved: [0; 4],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct VaPictureParameterBufferHevc {
    curr_pic: VaPictureHevc,
    reference_frames: [VaPictureHevc; 15],
    pic_width_in_luma_samples: u16,
    pic_height_in_luma_samples: u16,
    pic_fields: u32,
    sps_max_dec_pic_buffering_minus1: u8,
    bit_depth_luma_minus8: u8,
    bit_depth_chroma_minus8: u8,
    pcm_sample_bit_depth_luma_minus1: u8,
    pcm_sample_bit_depth_chroma_minus1: u8,
    log2_min_luma_coding_block_size_minus3: u8,
    log2_diff_max_min_luma_coding_block_size: u8,
    log2_min_transform_block_size_minus2: u8,
    log2_diff_max_min_transform_block_size: u8,
    log2_min_pcm_luma_coding_block_size_minus3: u8,
    log2_diff_max_min_pcm_luma_coding_block_size: u8,
    max_transform_hierarchy_depth_intra: u8,
    max_transform_hierarchy_depth_inter: u8,
    init_qp_minus26: i8,
    diff_cu_qp_delta_depth: u8,
    pps_cb_qp_offset: i8,
    pps_cr_qp_offset: i8,
    log2_parallel_merge_level_minus2: u8,
    num_tile_columns_minus1: u8,
    num_tile_rows_minus1: u8,
    column_width_minus1: [u16; 19],
    row_height_minus1: [u16; 21],
    slice_parsing_fields: u32,
    log2_max_pic_order_cnt_lsb_minus4: u8,
    num_short_term_ref_pic_sets: u8,
    num_long_term_ref_pic_sps: u8,
    num_ref_idx_l0_default_active_minus1: u8,
    num_ref_idx_l1_default_active_minus1: u8,
    pps_beta_offset_div2: i8,
    pps_tc_offset_div2: i8,
    num_extra_slice_header_bits: u8,
    st_rps_bits: u32,
    va_reserved: [u32; 8],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VaSliceParameterBufferHevc {
    slice_data_size: u32,
    slice_data_offset: u32,
    slice_data_flag: u32,
    slice_data_byte_offset: u32,
    slice_segment_address: u32,
    ref_pic_list: [[u8; 15]; 2],
    long_slice_flags: u32,
    collocated_ref_idx: u8,
    num_ref_idx_l0_active_minus1: u8,
    num_ref_idx_l1_active_minus1: u8,
    slice_qp_delta: i8,
    slice_cb_qp_offset: i8,
    slice_cr_qp_offset: i8,
    slice_beta_offset_div2: i8,
    slice_tc_offset_div2: i8,
    luma_log2_weight_denom: u8,
    delta_chroma_log2_weight_denom: i8,
    delta_luma_weight_l0: [i8; 15],
    luma_offset_l0: [i8; 15],
    delta_chroma_weight_l0: [[i8; 2]; 15],
    chroma_offset_l0: [[i8; 2]; 15],
    delta_luma_weight_l1: [i8; 15],
    luma_offset_l1: [i8; 15],
    delta_chroma_weight_l1: [[i8; 2]; 15],
    chroma_offset_l1: [[i8; 2]; 15],
    five_minus_max_num_merge_cand: u8,
    num_entry_point_offsets: u16,
    entry_offset_to_subset_array: u16,
    slice_data_num_emu_prevn_bytes: u16,
    va_reserved: [u32; 2],
}

impl Default for VaSliceParameterBufferHevc {
    fn default() -> Self {
        Self {
            slice_data_size: 0,
            slice_data_offset: 0,
            slice_data_flag: VA_SLICE_DATA_FLAG_ALL,
            slice_data_byte_offset: 0,
            slice_segment_address: 0,
            ref_pic_list: [[0xFF; 15]; 2],
            long_slice_flags: 0,
            collocated_ref_idx: 0xFF,
            num_ref_idx_l0_active_minus1: 0,
            num_ref_idx_l1_active_minus1: 0,
            slice_qp_delta: 0,
            slice_cb_qp_offset: 0,
            slice_cr_qp_offset: 0,
            slice_beta_offset_div2: 0,
            slice_tc_offset_div2: 0,
            luma_log2_weight_denom: 0,
            delta_chroma_log2_weight_denom: 0,
            delta_luma_weight_l0: [0; 15],
            luma_offset_l0: [0; 15],
            delta_chroma_weight_l0: [[0; 2]; 15],
            chroma_offset_l0: [[0; 2]; 15],
            delta_luma_weight_l1: [0; 15],
            luma_offset_l1: [0; 15],
            delta_chroma_weight_l1: [[0; 2]; 15],
            chroma_offset_l1: [[0; 2]; 15],
            five_minus_max_num_merge_cand: 0,
            num_entry_point_offsets: 0,
            entry_offset_to_subset_array: 0,
            slice_data_num_emu_prevn_bytes: 0,
            va_reserved: [0; 2],
        }
    }
}

const _: () = {
    assert!(size_of::<VaPictureHevc>() == 28);
    assert!(size_of::<VaPictureParameterBufferHevc>() == 604);
    assert!(size_of::<VaSliceParameterBufferHevc>() == 264);
};

// ---------------------------------------------------------------------------
// Minimal bit reader + emulation prevention removal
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
            .ok_or_else(|| MediaError::InvalidData("HEVC bitstream truncated".into()))?;
        self.bit_pos += 1;
        Ok((byte >> bit_idx) & 1)
    }

    fn read_bits(&mut self, n: u32) -> Result<u32> {
        if n > 32 {
            return Err(MediaError::InvalidData("HEVC read_bits > 32".into()));
        }
        let mut val = 0u32;
        for _ in 0..n {
            val = (val << 1) | u32::from(self.read_bit()?);
        }
        Ok(val)
    }

    fn skip_bits(&mut self, n: usize) -> Result<()> {
        let total = self.data.len().saturating_mul(8);
        let next = self
            .bit_pos
            .checked_add(n)
            .ok_or_else(|| MediaError::InvalidData("HEVC bit_pos overflow".into()))?;
        if next > total {
            return Err(MediaError::InvalidData("HEVC bitstream truncated".into()));
        }
        self.bit_pos = next;
        Ok(())
    }

    fn read_ue(&mut self) -> Result<u32> {
        let mut zeros = 0u32;
        while self.read_bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return Err(MediaError::InvalidData("HEVC ue(v) overflow".into()));
            }
        }
        if zeros == 0 {
            return Ok(0);
        }
        let tail = self.read_bits(zeros)?;
        Ok(((1u32 << zeros) - 1).saturating_add(tail))
    }

    fn read_se(&mut self) -> Result<i32> {
        let code = self.read_ue()?;
        let val = i64::from(code.div_ceil(2));
        Ok(if (code & 1) == 0 {
            (-val) as i32
        } else {
            val as i32
        })
    }

    fn byte_align_to_header_end(&mut self) {
        let rem = self.bit_pos % 8;
        if rem != 0 {
            self.bit_pos += 8 - rem;
        }
    }
}

fn remove_emulation_prevention(raw: &[u8], limit: usize) -> (Vec<u8>, usize) {
    let cap = raw.len().min(limit);
    let mut out = Vec::with_capacity(cap);
    let mut zeros = 0u8;
    let mut emu_count = 0usize;
    let mut i = 0usize;
    while i < raw.len() && out.len() < limit {
        let b = raw[i];
        if zeros >= 2 && b == 0x03 && i + 1 < raw.len() && raw[i + 1] <= 0x03 {
            emu_count += 1;
            zeros = 0;
            i += 1;
            continue;
        }
        out.push(b);
        if b == 0 {
            zeros = zeros.saturating_add(1);
        } else {
            zeros = 0;
        }
        i += 1;
    }
    (out, emu_count)
}

fn count_emu_in_prefix(raw: &[u8], rbsp_len: usize) -> usize {
    let mut out_len = 0usize;
    let mut zeros = 0u8;
    let mut emu = 0usize;
    let mut i = 0usize;
    while i < raw.len() && out_len < rbsp_len {
        let b = raw[i];
        if zeros >= 2 && b == 0x03 && i + 1 < raw.len() && raw[i + 1] <= 0x03 {
            emu += 1;
            zeros = 0;
            i += 1;
            continue;
        }
        out_len += 1;
        zeros = if b == 0 { zeros.saturating_add(1) } else { 0 };
        i += 1;
    }
    emu
}

// ---------------------------------------------------------------------------
// HEVC SPS / PPS / Slice header structs & parsers
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
struct ShortTermRps {
    delta_poc_s0: Vec<i32>,
    used_s0: Vec<bool>,
    delta_poc_s1: Vec<i32>,
    used_s1: Vec<bool>,
}

#[derive(Clone, Debug)]
struct HevcSps {
    sps_id: u8,
    chroma_format_idc: u8,
    separate_colour_plane_flag: bool,
    pic_width: u16,
    pic_height: u16,
    bit_depth_luma_minus8: u8,
    bit_depth_chroma_minus8: u8,
    log2_max_poc_lsb: u8,
    sps_max_dec_pic_buffering_minus1: u8,
    log2_min_cb_size_minus3: u8,
    log2_diff_max_min_cb_size: u8,
    log2_min_tb_size_minus2: u8,
    log2_diff_max_min_tb_size: u8,
    max_transform_hierarchy_depth_inter: u8,
    max_transform_hierarchy_depth_intra: u8,
    scaling_list_enabled_flag: bool,
    amp_enabled_flag: bool,
    sample_adaptive_offset_enabled_flag: bool,
    pcm_enabled_flag: bool,
    pcm_sample_bit_depth_luma_minus1: u8,
    pcm_sample_bit_depth_chroma_minus1: u8,
    log2_min_pcm_cb_size_minus3: u8,
    log2_diff_max_min_pcm_cb_size: u8,
    pcm_loop_filter_disabled_flag: bool,
    st_rps: Vec<ShortTermRps>,
    long_term_ref_pics_present_flag: bool,
    num_long_term_ref_pics_sps: u8,
    temporal_mvp_enabled_flag: bool,
    strong_intra_smoothing_enabled_flag: bool,
}

impl HevcSps {
    fn ctb_size_y(&self) -> u32 {
        1u32 << (u32::from(self.log2_min_cb_size_minus3)
            + 3
            + u32::from(self.log2_diff_max_min_cb_size))
    }

    fn pic_size_in_ctbs_y(&self) -> u32 {
        let ctb = self.ctb_size_y().max(1);
        let cw = u32::from(self.pic_width).div_ceil(ctb);
        let ch = u32::from(self.pic_height).div_ceil(ctb);
        cw.saturating_mul(ch)
    }

    fn ceil_log2_pic_size_in_ctbs_y(&self) -> u32 {
        let n = self.pic_size_in_ctbs_y();
        if n <= 1 {
            0
        } else {
            u32::BITS - (n - 1).leading_zeros()
        }
    }
}

#[derive(Clone, Debug)]
struct HevcPps {
    pps_id: u8,
    sps_id: u8,
    dependent_slice_segments_enabled_flag: bool,
    output_flag_present_flag: bool,
    num_extra_slice_header_bits: u8,
    sign_data_hiding_enabled_flag: bool,
    cabac_init_present_flag: bool,
    num_ref_idx_l0_default_active_minus1: u8,
    num_ref_idx_l1_default_active_minus1: u8,
    init_qp_minus26: i8,
    constrained_intra_pred_flag: bool,
    transform_skip_enabled_flag: bool,
    cu_qp_delta_enabled_flag: bool,
    diff_cu_qp_delta_depth: u8,
    cb_qp_offset: i8,
    cr_qp_offset: i8,
    pps_slice_chroma_qp_offsets_present_flag: bool,
    weighted_pred_flag: bool,
    weighted_bipred_flag: bool,
    transquant_bypass_enabled_flag: bool,
    tiles_enabled_flag: bool,
    entropy_coding_sync_enabled_flag: bool,
    num_tile_columns_minus1: u8,
    num_tile_rows_minus1: u8,
    column_width_minus1: [u16; 19],
    row_height_minus1: [u16; 21],
    loop_filter_across_tiles_enabled_flag: bool,
    pps_loop_filter_across_slices_enabled_flag: bool,
    deblocking_filter_override_enabled_flag: bool,
    pps_deblocking_filter_disabled_flag: bool,
    pps_beta_offset_div2: i8,
    pps_tc_offset_div2: i8,
    lists_modification_present_flag: bool,
    log2_parallel_merge_level_minus2: u8,
    slice_segment_header_extension_present_flag: bool,
}

fn skip_profile_tier_level(br: &mut BitReader<'_>, max_sub_layers_minus1: u8) -> Result<()> {
    br.skip_bits(2 + 1 + 5 + 32 + 48 + 8)?;
    let mut sub_profile = [false; 8];
    let mut sub_level = [false; 8];
    for i in 0..usize::from(max_sub_layers_minus1.min(7)) {
        sub_profile[i] = br.read_bit()? != 0;
        sub_level[i] = br.read_bit()? != 0;
    }
    if max_sub_layers_minus1 > 0 {
        for _ in max_sub_layers_minus1..8 {
            br.skip_bits(2)?;
        }
    }
    for i in 0..usize::from(max_sub_layers_minus1.min(7)) {
        if sub_profile[i] {
            br.skip_bits(88)?;
        }
        if sub_level[i] {
            br.skip_bits(8)?;
        }
    }
    Ok(())
}

fn parse_short_term_rps(
    br: &mut BitReader<'_>,
    st_rps_idx: usize,
    prev_list: &[ShortTermRps],
) -> Result<ShortTermRps> {
    let inter_flag = if st_rps_idx != 0 {
        br.read_bit()? != 0
    } else {
        false
    };
    if inter_flag {
        let delta_idx_minus1 = if st_rps_idx == prev_list.len() {
            br.read_ue()? as usize
        } else {
            0
        };
        let ref_idx = st_rps_idx
            .checked_sub(delta_idx_minus1 + 1)
            .ok_or_else(|| MediaError::InvalidData("HEVC st_rps ref_idx underflow".into()))?;
        let ref_rps = prev_list
            .get(ref_idx)
            .ok_or_else(|| MediaError::InvalidData("HEVC st_rps missing reference".into()))?;
        let delta_rps_sign = br.read_bit()? != 0;
        let abs_delta_rps_minus1 = br.read_ue()? as i32;
        let delta_rps = if delta_rps_sign {
            -(abs_delta_rps_minus1 + 1)
        } else {
            abs_delta_rps_minus1 + 1
        };
        let num_ref_pics = ref_rps.delta_poc_s0.len() + ref_rps.delta_poc_s1.len();
        let mut used = Vec::with_capacity(num_ref_pics + 1);
        let mut use_delta = Vec::with_capacity(num_ref_pics + 1);
        for _ in 0..=num_ref_pics {
            let u = br.read_bit()? != 0;
            used.push(u);
            let ud = if u { true } else { br.read_bit()? != 0 };
            use_delta.push(ud);
        }
        let mut out = ShortTermRps::default();
        let n0 = ref_rps.delta_poc_s0.len();
        let n1 = ref_rps.delta_poc_s1.len();
        // Negative entries (S0)
        for j in (0..n1).rev() {
            let d_poc = ref_rps.delta_poc_s1[j] + delta_rps;
            if d_poc < 0 && use_delta[n0 + j] {
                out.delta_poc_s0.push(d_poc);
                out.used_s0.push(used[n0 + j]);
            }
        }
        if delta_rps < 0 && use_delta[num_ref_pics] {
            out.delta_poc_s0.push(delta_rps);
            out.used_s0.push(used[num_ref_pics]);
        }
        for j in 0..n0 {
            let d_poc = ref_rps.delta_poc_s0[j] + delta_rps;
            if d_poc < 0 && use_delta[j] {
                out.delta_poc_s0.push(d_poc);
                out.used_s0.push(used[j]);
            }
        }
        // Positive entries (S1)
        for j in (0..n0).rev() {
            let d_poc = ref_rps.delta_poc_s0[j] + delta_rps;
            if d_poc > 0 && use_delta[j] {
                out.delta_poc_s1.push(d_poc);
                out.used_s1.push(used[j]);
            }
        }
        if delta_rps > 0 && use_delta[num_ref_pics] {
            out.delta_poc_s1.push(delta_rps);
            out.used_s1.push(used[num_ref_pics]);
        }
        for j in 0..n1 {
            let d_poc = ref_rps.delta_poc_s1[j] + delta_rps;
            if d_poc > 0 && use_delta[n0 + j] {
                out.delta_poc_s1.push(d_poc);
                out.used_s1.push(used[n0 + j]);
            }
        }
        Ok(out)
    } else {
        let num_neg = br.read_ue()? as usize;
        let num_pos = br.read_ue()? as usize;
        if num_neg > 16 || num_pos > 16 {
            return Err(MediaError::InvalidData("HEVC st_rps count > 16".into()));
        }
        let mut out = ShortTermRps::default();
        let mut acc = 0i32;
        for _ in 0..num_neg {
            let d = br.read_ue()? as i32 + 1;
            acc -= d;
            out.delta_poc_s0.push(acc);
            out.used_s0.push(br.read_bit()? != 0);
        }
        acc = 0;
        for _ in 0..num_pos {
            let d = br.read_ue()? as i32 + 1;
            acc += d;
            out.delta_poc_s1.push(acc);
            out.used_s1.push(br.read_bit()? != 0);
        }
        Ok(out)
    }
}

fn skip_scaling_list_data(br: &mut BitReader<'_>) -> Result<()> {
    for size_id in 0..4u32 {
        let num_matrices = if size_id == 3 { 2 } else { 6 };
        for _ in 0..num_matrices {
            let flag = br.read_bit()?;
            if flag == 0 {
                let _ = br.read_ue()?;
            } else {
                let coef_num = (1u32 << (4 + (size_id << 1))).min(64);
                if size_id > 1 {
                    let _ = br.read_se()?;
                }
                for _ in 0..coef_num {
                    let _ = br.read_se()?;
                }
            }
        }
    }
    Ok(())
}

fn parse_hevc_sps(nal_body: &[u8]) -> Result<HevcSps> {
    let (rbsp, _) = remove_emulation_prevention(nal_body, nal_body.len());
    let mut br = BitReader::new(&rbsp);
    let _vps_id = br.read_bits(4)?;
    let max_sub_layers_minus1 = br.read_bits(3)? as u8;
    let _temporal_id_nesting = br.read_bit()?;
    skip_profile_tier_level(&mut br, max_sub_layers_minus1)?;
    let sps_id = br.read_ue()? as u8;
    let chroma_format_idc = br.read_ue()? as u8;
    let separate_colour_plane_flag = if chroma_format_idc == 3 {
        br.read_bit()? != 0
    } else {
        false
    };
    let pic_width = br.read_ue()? as u16;
    let pic_height = br.read_ue()? as u16;
    let conformance_window_flag = br.read_bit()? != 0;
    if conformance_window_flag {
        let _ = br.read_ue()?;
        let _ = br.read_ue()?;
        let _ = br.read_ue()?;
        let _ = br.read_ue()?;
    }
    let bit_depth_luma_minus8 = br.read_ue()? as u8;
    let bit_depth_chroma_minus8 = br.read_ue()? as u8;
    let log2_max_poc_lsb = (br.read_ue()? as u8).saturating_add(4);
    let sub_layer_ordering_info = br.read_bit()? != 0;
    let start_i = if sub_layer_ordering_info {
        0
    } else {
        max_sub_layers_minus1
    };
    let mut max_dpb_minus1 = 0u8;
    for _ in start_i..=max_sub_layers_minus1 {
        max_dpb_minus1 = br.read_ue()? as u8;
        let _ = br.read_ue()?; // max_num_reorder_pics
        let _ = br.read_ue()?; // max_latency_increase_plus1
    }
    let log2_min_cb_size_minus3 = br.read_ue()? as u8;
    let log2_diff_max_min_cb_size = br.read_ue()? as u8;
    let log2_min_tb_size_minus2 = br.read_ue()? as u8;
    let log2_diff_max_min_tb_size = br.read_ue()? as u8;
    let max_transform_hierarchy_depth_inter = br.read_ue()? as u8;
    let max_transform_hierarchy_depth_intra = br.read_ue()? as u8;
    let scaling_list_enabled_flag = br.read_bit()? != 0;
    if scaling_list_enabled_flag && br.read_bit()? != 0 {
        skip_scaling_list_data(&mut br)?;
    }
    let amp_enabled_flag = br.read_bit()? != 0;
    let sample_adaptive_offset_enabled_flag = br.read_bit()? != 0;
    let pcm_enabled_flag = br.read_bit()? != 0;
    let (mut pcm_luma, mut pcm_chroma, mut log2_min_pcm, mut log2_diff_pcm, mut pcm_lf_disabled) =
        (0u8, 0u8, 0u8, 0u8, false);
    if pcm_enabled_flag {
        pcm_luma = br.read_bits(4)? as u8;
        pcm_chroma = br.read_bits(4)? as u8;
        log2_min_pcm = br.read_ue()? as u8;
        log2_diff_pcm = br.read_ue()? as u8;
        pcm_lf_disabled = br.read_bit()? != 0;
    }
    let num_st_rps = br.read_ue()? as usize;
    if num_st_rps > 64 {
        return Err(MediaError::InvalidData("HEVC num_st_rps > 64".into()));
    }
    let mut st_rps = Vec::with_capacity(num_st_rps);
    for idx in 0..num_st_rps {
        let rps = parse_short_term_rps(&mut br, idx, &st_rps)?;
        st_rps.push(rps);
    }
    let long_term_ref_pics_present_flag = br.read_bit()? != 0;
    let mut num_lt_sps = 0u8;
    if long_term_ref_pics_present_flag {
        num_lt_sps = br.read_ue()? as u8;
        for _ in 0..num_lt_sps {
            br.skip_bits(usize::from(log2_max_poc_lsb) + 1)?;
        }
    }
    let temporal_mvp_enabled_flag = br.read_bit()? != 0;
    let strong_intra_smoothing_enabled_flag = br.read_bit()? != 0;

    Ok(HevcSps {
        sps_id,
        chroma_format_idc,
        separate_colour_plane_flag,
        pic_width,
        pic_height,
        bit_depth_luma_minus8,
        bit_depth_chroma_minus8,
        log2_max_poc_lsb,
        sps_max_dec_pic_buffering_minus1: max_dpb_minus1,
        log2_min_cb_size_minus3,
        log2_diff_max_min_cb_size,
        log2_min_tb_size_minus2,
        log2_diff_max_min_tb_size,
        max_transform_hierarchy_depth_inter,
        max_transform_hierarchy_depth_intra,
        scaling_list_enabled_flag,
        amp_enabled_flag,
        sample_adaptive_offset_enabled_flag,
        pcm_enabled_flag,
        pcm_sample_bit_depth_luma_minus1: pcm_luma,
        pcm_sample_bit_depth_chroma_minus1: pcm_chroma,
        log2_min_pcm_cb_size_minus3: log2_min_pcm,
        log2_diff_max_min_pcm_cb_size: log2_diff_pcm,
        pcm_loop_filter_disabled_flag: pcm_lf_disabled,
        st_rps,
        long_term_ref_pics_present_flag,
        num_long_term_ref_pics_sps: num_lt_sps,
        temporal_mvp_enabled_flag,
        strong_intra_smoothing_enabled_flag,
    })
}

fn parse_hevc_pps(nal_body: &[u8]) -> Result<HevcPps> {
    let (rbsp, _) = remove_emulation_prevention(nal_body, nal_body.len());
    let mut br = BitReader::new(&rbsp);
    let pps_id = br.read_ue()? as u8;
    let sps_id = br.read_ue()? as u8;
    let dependent_slice_segments_enabled_flag = br.read_bit()? != 0;
    let output_flag_present_flag = br.read_bit()? != 0;
    let num_extra_slice_header_bits = br.read_bits(3)? as u8;
    let sign_data_hiding_enabled_flag = br.read_bit()? != 0;
    let cabac_init_present_flag = br.read_bit()? != 0;
    let num_ref_idx_l0_default_active_minus1 = br.read_ue()? as u8;
    let num_ref_idx_l1_default_active_minus1 = br.read_ue()? as u8;
    let init_qp_minus26 = br.read_se()? as i8;
    let constrained_intra_pred_flag = br.read_bit()? != 0;
    let transform_skip_enabled_flag = br.read_bit()? != 0;
    let cu_qp_delta_enabled_flag = br.read_bit()? != 0;
    let diff_cu_qp_delta_depth = if cu_qp_delta_enabled_flag {
        br.read_ue()? as u8
    } else {
        0
    };
    let cb_qp_offset = br.read_se()? as i8;
    let cr_qp_offset = br.read_se()? as i8;
    let pps_slice_chroma_qp_offsets_present_flag = br.read_bit()? != 0;
    let weighted_pred_flag = br.read_bit()? != 0;
    let weighted_bipred_flag = br.read_bit()? != 0;
    let transquant_bypass_enabled_flag = br.read_bit()? != 0;
    let tiles_enabled_flag = br.read_bit()? != 0;
    let entropy_coding_sync_enabled_flag = br.read_bit()? != 0;
    let mut num_tile_columns_minus1 = 0u8;
    let mut num_tile_rows_minus1 = 0u8;
    let mut column_width_minus1 = [0u16; 19];
    let mut row_height_minus1 = [0u16; 21];
    let mut loop_filter_across_tiles_enabled_flag = true;
    if tiles_enabled_flag {
        num_tile_columns_minus1 = (br.read_ue()? as u8).min(19);
        num_tile_rows_minus1 = (br.read_ue()? as u8).min(21);
        let uniform_spacing_flag = br.read_bit()? != 0;
        if !uniform_spacing_flag {
            for slot in column_width_minus1
                .iter_mut()
                .take(usize::from(num_tile_columns_minus1))
            {
                *slot = br.read_ue()? as u16;
            }
            for slot in row_height_minus1
                .iter_mut()
                .take(usize::from(num_tile_rows_minus1))
            {
                *slot = br.read_ue()? as u16;
            }
        }
        loop_filter_across_tiles_enabled_flag = br.read_bit()? != 0;
    }
    let pps_loop_filter_across_slices_enabled_flag = br.read_bit()? != 0;
    let deblocking_filter_control_present_flag = br.read_bit()? != 0;
    let mut deblocking_filter_override_enabled_flag = false;
    let mut pps_deblocking_filter_disabled_flag = false;
    let mut pps_beta_offset_div2 = 0i8;
    let mut pps_tc_offset_div2 = 0i8;
    if deblocking_filter_control_present_flag {
        deblocking_filter_override_enabled_flag = br.read_bit()? != 0;
        pps_deblocking_filter_disabled_flag = br.read_bit()? != 0;
        if !pps_deblocking_filter_disabled_flag {
            pps_beta_offset_div2 = br.read_se()? as i8;
            pps_tc_offset_div2 = br.read_se()? as i8;
        }
    }
    let pps_scaling_list_data_present_flag = br.read_bit()? != 0;
    if pps_scaling_list_data_present_flag {
        skip_scaling_list_data(&mut br)?;
    }
    let lists_modification_present_flag = br.read_bit()? != 0;
    let log2_parallel_merge_level_minus2 = br.read_ue()? as u8;
    let slice_segment_header_extension_present_flag = br.read_bit()? != 0;

    Ok(HevcPps {
        pps_id,
        sps_id,
        dependent_slice_segments_enabled_flag,
        output_flag_present_flag,
        num_extra_slice_header_bits,
        sign_data_hiding_enabled_flag,
        cabac_init_present_flag,
        num_ref_idx_l0_default_active_minus1,
        num_ref_idx_l1_default_active_minus1,
        init_qp_minus26,
        constrained_intra_pred_flag,
        transform_skip_enabled_flag,
        cu_qp_delta_enabled_flag,
        diff_cu_qp_delta_depth,
        cb_qp_offset,
        cr_qp_offset,
        pps_slice_chroma_qp_offsets_present_flag,
        weighted_pred_flag,
        weighted_bipred_flag,
        transquant_bypass_enabled_flag,
        tiles_enabled_flag,
        entropy_coding_sync_enabled_flag,
        num_tile_columns_minus1,
        num_tile_rows_minus1,
        column_width_minus1,
        row_height_minus1,
        loop_filter_across_tiles_enabled_flag,
        pps_loop_filter_across_slices_enabled_flag,
        deblocking_filter_override_enabled_flag,
        pps_deblocking_filter_disabled_flag,
        pps_beta_offset_div2,
        pps_tc_offset_div2,
        lists_modification_present_flag,
        log2_parallel_merge_level_minus2,
        slice_segment_header_extension_present_flag,
    })
}

struct ParsedSliceHeader {
    pps_id: u8,
    slice_segment_address: u32,
    dependent_slice_segment_flag: bool,
    slice_type: u8, // 0=B, 1=P, 2=I
    poc_lsb: u32,
    rps: ShortTermRps,
    list_entry_l0: Option<Vec<usize>>,
    list_entry_l1: Option<Vec<usize>>,
    slice_sao_luma_flag: bool,
    slice_sao_chroma_flag: bool,
    slice_temporal_mvp_enabled_flag: bool,
    mvd_l1_zero_flag: bool,
    cabac_init_flag: bool,
    collocated_from_l0_flag: bool,
    collocated_ref_idx: u8,
    num_ref_idx_l0_active_minus1: u8,
    num_ref_idx_l1_active_minus1: u8,
    luma_log2_weight_denom: u8,
    delta_chroma_log2_weight_denom: i8,
    delta_luma_weight_l0: [i8; 15],
    luma_offset_l0: [i8; 15],
    delta_chroma_weight_l0: [[i8; 2]; 15],
    chroma_offset_l0: [[i8; 2]; 15],
    delta_luma_weight_l1: [i8; 15],
    luma_offset_l1: [i8; 15],
    delta_chroma_weight_l1: [[i8; 2]; 15],
    chroma_offset_l1: [[i8; 2]; 15],
    five_minus_max_num_merge_cand: u8,
    slice_qp_delta: i8,
    slice_cb_qp_offset: i8,
    slice_cr_qp_offset: i8,
    slice_deblocking_filter_disabled_flag: bool,
    slice_beta_offset_div2: i8,
    slice_tc_offset_div2: i8,
    slice_loop_filter_across_slices_enabled_flag: bool,
    slice_data_byte_offset: u32,
    slice_data_num_emu_prevn_bytes: u16,
    is_idr: bool,
    is_rap: bool,
}

#[allow(clippy::too_many_arguments)]
fn parse_pred_weight_table(
    br: &mut BitReader<'_>,
    chroma_format_idc: u8,
    slice_type: u8,
    num_l0_minus1: u8,
    num_l1_minus1: u8,
    out: &mut ParsedSliceHeader,
) -> Result<()> {
    let luma_log2_wd = br.read_ue()? as u8;
    out.luma_log2_weight_denom = luma_log2_wd;
    let mut chroma_log2_wd = i32::from(luma_log2_wd);
    if chroma_format_idc != 0 {
        let delta = br.read_se()?;
        out.delta_chroma_log2_weight_denom = delta as i8;
        chroma_log2_wd += delta;
    }
    let count0 = (usize::from(num_l0_minus1) + 1).min(15);
    let mut luma_w0_flag = [false; 15];
    for flag in luma_w0_flag.iter_mut().take(count0) {
        *flag = br.read_bit()? != 0;
    }
    let mut chroma_w0_flag = [false; 15];
    if chroma_format_idc != 0 {
        for flag in chroma_w0_flag.iter_mut().take(count0) {
            *flag = br.read_bit()? != 0;
        }
    }
    for i in 0..count0 {
        if luma_w0_flag[i] {
            out.delta_luma_weight_l0[i] = br.read_se()? as i8;
            out.luma_offset_l0[i] = br.read_se()? as i8;
        }
        if chroma_w0_flag[i] {
            let denom = chroma_log2_wd.clamp(0, 7);
            for c in 0..2 {
                out.delta_chroma_weight_l0[i][c] = br.read_se()? as i8;
                let delta_off = br.read_se()?;
                let chroma_weight = (1i32 << denom) + i32::from(out.delta_chroma_weight_l0[i][c]);
                let off = 128 + delta_off - ((128 * chroma_weight) >> denom);
                out.chroma_offset_l0[i][c] = off.clamp(-128, 127) as i8;
            }
        }
    }
    if slice_type == 0 {
        let count1 = (usize::from(num_l1_minus1) + 1).min(15);
        let mut luma_w1_flag = [false; 15];
        for flag in luma_w1_flag.iter_mut().take(count1) {
            *flag = br.read_bit()? != 0;
        }
        let mut chroma_w1_flag = [false; 15];
        if chroma_format_idc != 0 {
            for flag in chroma_w1_flag.iter_mut().take(count1) {
                *flag = br.read_bit()? != 0;
            }
        }
        for i in 0..count1 {
            if luma_w1_flag[i] {
                out.delta_luma_weight_l1[i] = br.read_se()? as i8;
                out.luma_offset_l1[i] = br.read_se()? as i8;
            }
            if chroma_w1_flag[i] {
                let denom = chroma_log2_wd.clamp(0, 7);
                for c in 0..2 {
                    out.delta_chroma_weight_l1[i][c] = br.read_se()? as i8;
                    let delta_off = br.read_se()?;
                    let chroma_weight =
                        (1i32 << denom) + i32::from(out.delta_chroma_weight_l1[i][c]);
                    let off = 128 + delta_off - ((128 * chroma_weight) >> denom);
                    out.chroma_offset_l1[i][c] = off.clamp(-128, 127) as i8;
                }
            }
        }
    }
    Ok(())
}

fn parse_slice_header(
    nal_type: u8,
    nal: &[u8],
    sps_map: &HashMap<u8, HevcSps>,
    pps_map: &HashMap<u8, HevcPps>,
) -> Result<ParsedSliceHeader> {
    if nal.len() < 3 {
        return Err(MediaError::InvalidData("HEVC slice NAL too short".into()));
    }
    let body = &nal[2..];
    let (rbsp, _) = remove_emulation_prevention(body, body.len().min(512));
    let mut br = BitReader::new(&rbsp);

    let first_slice_segment_in_pic_flag = br.read_bit()? != 0;
    let is_rap = (NAL_BLA_W_LP..=NAL_CRA_NUT).contains(&nal_type);
    let is_idr = nal_type == NAL_IDR_W_RADL || nal_type == NAL_IDR_N_LP;
    if is_rap {
        let _no_output_of_prior_pics = br.read_bit()?;
    }
    let pps_id = br.read_ue()? as u8;
    let pps = pps_map
        .get(&pps_id)
        .ok_or_else(|| MediaError::InvalidData(format!("missing HEVC PPS {pps_id}")))?;
    let sps = sps_map
        .get(&pps.sps_id)
        .ok_or_else(|| MediaError::InvalidData(format!("missing HEVC SPS {}", pps.sps_id)))?;

    let mut dependent_slice_segment_flag = false;
    let mut slice_segment_address = 0u32;
    if !first_slice_segment_in_pic_flag {
        if pps.dependent_slice_segments_enabled_flag {
            dependent_slice_segment_flag = br.read_bit()? != 0;
        }
        let addr_bits = sps.ceil_log2_pic_size_in_ctbs_y();
        if addr_bits > 0 {
            slice_segment_address = br.read_bits(addr_bits)?;
        }
    }

    let mut out = ParsedSliceHeader {
        pps_id,
        slice_segment_address,
        dependent_slice_segment_flag,
        slice_type: 2,
        poc_lsb: 0,
        rps: ShortTermRps::default(),
        list_entry_l0: None,
        list_entry_l1: None,
        slice_sao_luma_flag: false,
        slice_sao_chroma_flag: false,
        slice_temporal_mvp_enabled_flag: false,
        mvd_l1_zero_flag: false,
        cabac_init_flag: false,
        collocated_from_l0_flag: true,
        collocated_ref_idx: 0xFF,
        num_ref_idx_l0_active_minus1: pps.num_ref_idx_l0_default_active_minus1,
        num_ref_idx_l1_active_minus1: pps.num_ref_idx_l1_default_active_minus1,
        luma_log2_weight_denom: 0,
        delta_chroma_log2_weight_denom: 0,
        delta_luma_weight_l0: [0; 15],
        luma_offset_l0: [0; 15],
        delta_chroma_weight_l0: [[0; 2]; 15],
        chroma_offset_l0: [[0; 2]; 15],
        delta_luma_weight_l1: [0; 15],
        luma_offset_l1: [0; 15],
        delta_chroma_weight_l1: [[0; 2]; 15],
        chroma_offset_l1: [[0; 2]; 15],
        five_minus_max_num_merge_cand: 0,
        slice_qp_delta: 0,
        slice_cb_qp_offset: 0,
        slice_cr_qp_offset: 0,
        slice_deblocking_filter_disabled_flag: pps.pps_deblocking_filter_disabled_flag,
        slice_beta_offset_div2: pps.pps_beta_offset_div2,
        slice_tc_offset_div2: pps.pps_tc_offset_div2,
        slice_loop_filter_across_slices_enabled_flag: pps
            .pps_loop_filter_across_slices_enabled_flag,
        slice_data_byte_offset: 0,
        slice_data_num_emu_prevn_bytes: 0,
        is_idr,
        is_rap,
    };

    let mut slice_type = 2u8;
    let mut poc_lsb = 0u32;
    let mut rps = ShortTermRps::default();
    let mut slice_sao_luma_flag = false;
    let mut slice_sao_chroma_flag = false;
    let mut slice_temporal_mvp_enabled_flag = false;
    let mut mvd_l1_zero_flag = false;
    let mut cabac_init_flag = false;
    let mut collocated_from_l0_flag = true;
    let mut collocated_ref_idx = 0xFFu8;
    let mut num_ref_idx_l0 = pps.num_ref_idx_l0_default_active_minus1;
    let mut num_ref_idx_l1 = pps.num_ref_idx_l1_default_active_minus1;
    let mut five_minus_max_num_merge_cand = 0u8;
    let mut slice_qp_delta = 0i8;
    let mut slice_cb_qp_offset = 0i8;
    let mut slice_cr_qp_offset = 0i8;
    let mut slice_deblocking_disabled = pps.pps_deblocking_filter_disabled_flag;
    let mut slice_beta = pps.pps_beta_offset_div2;
    let mut slice_tc = pps.pps_tc_offset_div2;
    let mut slice_lf_across_slices = pps.pps_loop_filter_across_slices_enabled_flag;

    if !dependent_slice_segment_flag {
        if pps.num_extra_slice_header_bits > 0 {
            br.skip_bits(usize::from(pps.num_extra_slice_header_bits))?;
        }
        slice_type = br.read_ue()? as u8;
        if pps.output_flag_present_flag {
            let _pic_output_flag = br.read_bit()?;
        }
        if sps.separate_colour_plane_flag {
            br.skip_bits(2)?;
        }
        if !is_idr {
            poc_lsb = br.read_bits(u32::from(sps.log2_max_poc_lsb))?;
            let st_rps_sps_flag = br.read_bit()? != 0;
            if st_rps_sps_flag {
                let idx = if sps.st_rps.len() > 1 {
                    let bits = u32::BITS - (sps.st_rps.len() - 1).leading_zeros();
                    br.read_bits(bits)? as usize
                } else {
                    0
                };
                if let Some(found) = sps.st_rps.get(idx) {
                    rps = found.clone();
                }
            } else {
                rps = parse_short_term_rps(&mut br, sps.st_rps.len(), &sps.st_rps)?;
            }
            if sps.long_term_ref_pics_present_flag {
                let num_lt_sps = if sps.num_long_term_ref_pics_sps > 0 {
                    br.read_ue()? as usize
                } else {
                    0
                };
                let num_lt_pics = br.read_ue()? as usize;
                for i in 0..(num_lt_sps + num_lt_pics) {
                    if i < num_lt_sps {
                        if sps.num_long_term_ref_pics_sps > 1 {
                            let bits =
                                u32::BITS - (sps.num_long_term_ref_pics_sps - 1).leading_zeros();
                            br.skip_bits(bits as usize)?;
                        }
                    } else {
                        br.skip_bits(usize::from(sps.log2_max_poc_lsb) + 1)?;
                    }
                    if br.read_bit()? != 0 {
                        let _ = br.read_ue()?;
                    }
                }
            }
            if sps.temporal_mvp_enabled_flag {
                slice_temporal_mvp_enabled_flag = br.read_bit()? != 0;
            }
        }
        if sps.sample_adaptive_offset_enabled_flag {
            slice_sao_luma_flag = br.read_bit()? != 0;
            if sps.chroma_format_idc != 0 {
                slice_sao_chroma_flag = br.read_bit()? != 0;
            }
        }
        if slice_type == 1 || slice_type == 0 {
            if br.read_bit()? != 0 {
                num_ref_idx_l0 = br.read_ue()? as u8;
                if slice_type == 0 {
                    num_ref_idx_l1 = br.read_ue()? as u8;
                }
            }
            if pps.lists_modification_present_flag {
                let num_total_curr = rps.used_s0.iter().filter(|&&u| u).count()
                    + rps.used_s1.iter().filter(|&&u| u).count();
                if num_total_curr > 1 {
                    let entry_bits = u32::BITS - (num_total_curr - 1).leading_zeros();
                    if br.read_bit()? != 0 {
                        let mut l0_entries = Vec::with_capacity(usize::from(num_ref_idx_l0) + 1);
                        for _ in 0..=num_ref_idx_l0 {
                            l0_entries.push(br.read_bits(entry_bits)? as usize);
                        }
                        out.list_entry_l0 = Some(l0_entries);
                    }
                    if slice_type == 0 && br.read_bit()? != 0 {
                        let mut l1_entries = Vec::with_capacity(usize::from(num_ref_idx_l1) + 1);
                        for _ in 0..=num_ref_idx_l1 {
                            l1_entries.push(br.read_bits(entry_bits)? as usize);
                        }
                        out.list_entry_l1 = Some(l1_entries);
                    }
                }
            }
            if slice_type == 0 {
                mvd_l1_zero_flag = br.read_bit()? != 0;
            }
            if pps.cabac_init_present_flag {
                cabac_init_flag = br.read_bit()? != 0;
            }
            if slice_temporal_mvp_enabled_flag {
                if slice_type == 0 {
                    collocated_from_l0_flag = br.read_bit()? != 0;
                }
                let active = if collocated_from_l0_flag {
                    num_ref_idx_l0
                } else {
                    num_ref_idx_l1
                };
                collocated_ref_idx = if active > 0 { br.read_ue()? as u8 } else { 0 };
            }
            if (pps.weighted_pred_flag && slice_type == 1)
                || (pps.weighted_bipred_flag && slice_type == 0)
            {
                parse_pred_weight_table(
                    &mut br,
                    sps.chroma_format_idc,
                    slice_type,
                    num_ref_idx_l0,
                    num_ref_idx_l1,
                    &mut out,
                )?;
            }
            five_minus_max_num_merge_cand = br.read_ue()? as u8;
        }
        slice_qp_delta = br.read_se()? as i8;
        if pps.pps_slice_chroma_qp_offsets_present_flag {
            slice_cb_qp_offset = br.read_se()? as i8;
            slice_cr_qp_offset = br.read_se()? as i8;
        }
        let mut deblocking_override = false;
        if pps.deblocking_filter_override_enabled_flag {
            deblocking_override = br.read_bit()? != 0;
        }
        if deblocking_override {
            slice_deblocking_disabled = br.read_bit()? != 0;
            if !slice_deblocking_disabled {
                slice_beta = br.read_se()? as i8;
                slice_tc = br.read_se()? as i8;
            }
        }
        if pps.pps_loop_filter_across_slices_enabled_flag
            && (slice_sao_luma_flag || slice_sao_chroma_flag || !slice_deblocking_disabled)
        {
            slice_lf_across_slices = br.read_bit()? != 0;
        }
    }

    if pps.tiles_enabled_flag || pps.entropy_coding_sync_enabled_flag {
        let num_entries = br.read_ue()? as usize;
        if num_entries > 0 {
            let offset_len = br.read_ue()? as usize + 1;
            br.skip_bits(num_entries.saturating_mul(offset_len))?;
        }
    }
    if pps.slice_segment_header_extension_present_flag {
        let ext_len = br.read_ue()? as usize;
        br.skip_bits(ext_len.saturating_mul(8))?;
    }

    // byte_alignment()
    let _ = br.read_bit()?;
    br.byte_align_to_header_end();
    let header_rbsp_bytes = br.bit_pos() / 8;
    let emu_bytes = count_emu_in_prefix(body, header_rbsp_bytes);

    out.slice_type = slice_type;
    out.poc_lsb = poc_lsb;
    out.rps = rps;
    out.slice_sao_luma_flag = slice_sao_luma_flag;
    out.slice_sao_chroma_flag = slice_sao_chroma_flag;
    out.slice_temporal_mvp_enabled_flag = slice_temporal_mvp_enabled_flag;
    out.mvd_l1_zero_flag = mvd_l1_zero_flag;
    out.cabac_init_flag = cabac_init_flag;
    out.collocated_from_l0_flag = collocated_from_l0_flag;
    out.collocated_ref_idx = collocated_ref_idx;
    out.num_ref_idx_l0_active_minus1 = num_ref_idx_l0;
    out.num_ref_idx_l1_active_minus1 = num_ref_idx_l1;
    out.five_minus_max_num_merge_cand = five_minus_max_num_merge_cand;
    out.slice_qp_delta = slice_qp_delta;
    out.slice_cb_qp_offset = slice_cb_qp_offset;
    out.slice_cr_qp_offset = slice_cr_qp_offset;
    out.slice_deblocking_filter_disabled_flag = slice_deblocking_disabled;
    out.slice_beta_offset_div2 = slice_beta;
    out.slice_tc_offset_div2 = slice_tc;
    out.slice_loop_filter_across_slices_enabled_flag = slice_lf_across_slices;
    out.slice_data_byte_offset = (2 + header_rbsp_bytes) as u32;
    out.slice_data_num_emu_prevn_bytes = emu_bytes as u16;
    Ok(out)
}

// ---------------------------------------------------------------------------
// hvcC / Annex B NAL extraction
// ---------------------------------------------------------------------------

fn split_annex_b(data: &[u8]) -> Vec<&[u8]> {
    let mut nals = Vec::new();
    let mut i = 0usize;
    let mut start = None;
    while i + 2 < data.len() {
        let sc_len = if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            Some(3)
        } else if i + 3 < data.len()
            && data[i] == 0
            && data[i + 1] == 0
            && data[i + 2] == 0
            && data[i + 3] == 1
        {
            Some(4)
        } else {
            None
        };
        if let Some(len) = sc_len {
            if let Some(s) = start
                && s < i
            {
                nals.push(&data[s..i]);
            }
            i += len;
            start = Some(i);
            continue;
        }
        i += 1;
    }
    if let Some(s) = start
        && s < data.len()
    {
        nals.push(&data[s..]);
    }
    nals
}

fn split_length_prefixed(data: &[u8], len_size: usize) -> Vec<&[u8]> {
    let mut nals = Vec::new();
    let mut pos = 0usize;
    while pos + len_size <= data.len() {
        let mut nal_len = 0usize;
        for b in &data[pos..pos + len_size] {
            nal_len = (nal_len << 8) | usize::from(*b);
        }
        pos += len_size;
        if nal_len == 0 || pos + nal_len > data.len() {
            break;
        }
        nals.push(&data[pos..pos + nal_len]);
        pos += nal_len;
    }
    nals
}

fn parse_hvcc_extradata(
    data: &[u8],
    sps_map: &mut HashMap<u8, HevcSps>,
    pps_map: &mut HashMap<u8, HevcPps>,
) -> Option<usize> {
    if data.len() < 23 || data[0] != 1 {
        return None;
    }
    let length_size = usize::from(data[21] & 0x03) + 1;
    let num_arrays = usize::from(data[22]);
    let mut pos = 23usize;
    for _ in 0..num_arrays {
        if pos + 3 > data.len() {
            break;
        }
        let nal_type = data[pos] & 0x3F;
        let num_nals = usize::from(u16::from_be_bytes([data[pos + 1], data[pos + 2]]));
        pos += 3;
        for _ in 0..num_nals {
            if pos + 2 > data.len() {
                break;
            }
            let nal_len = usize::from(u16::from_be_bytes([data[pos], data[pos + 1]]));
            pos += 2;
            if pos + nal_len > data.len() {
                break;
            }
            let nal = &data[pos..pos + nal_len];
            pos += nal_len;
            if nal.len() > 2 {
                if nal_type == NAL_SPS
                    && let Ok(sps) = parse_hevc_sps(&nal[2..])
                {
                    sps_map.insert(sps.sps_id, sps);
                } else if nal_type == NAL_PPS
                    && let Ok(pps) = parse_hevc_pps(&nal[2..])
                {
                    pps_map.insert(pps.pps_id, pps);
                }
            }
        }
    }
    Some(length_size)
}

// ---------------------------------------------------------------------------
// VA-API HEVC GPU pipeline & decoder
// ---------------------------------------------------------------------------

struct HevcGpuPipeline {
    width: u32,
    height: u32,
    context: ManuallyDrop<VaApiContext<'static>>,
    surfaces: ManuallyDrop<VaApiSurfaces<'static>>,
    config: ManuallyDrop<VaApiConfig<'static>>,
    display: *mut VaApiDisplay,
}

// SAFETY: `HevcGpuPipeline` owns the `VaApiDisplay` pointer exclusively and only exposes it
// through `&self`/`&mut self` on `VaApiHevcDecoder`, never sharing across threads.
unsafe impl Send for HevcGpuPipeline {}

impl Drop for HevcGpuPipeline {
    fn drop(&mut self) {
        // SAFETY: Reverse creation order guarantees `display` outlives context, surfaces, and config.
        unsafe {
            ManuallyDrop::drop(&mut self.context);
            ManuallyDrop::drop(&mut self.surfaces);
            ManuallyDrop::drop(&mut self.config);
            drop(Box::from_raw(self.display));
        }
    }
}

impl HevcGpuPipeline {
    fn new(width: u32, height: u32, main10: bool) -> Result<Self> {
        let dpy_ptr = Box::into_raw(Box::new(VaApiDisplay::open_default()?));
        // SAFETY: `dpy_ptr` stays valid until after `context`, `surfaces`, and `config` drop in `Drop`.
        let dpy_ref: &'static VaApiDisplay = unsafe { &*dpy_ptr };
        let profile = if main10 {
            VA_PROFILE_HEVC_MAIN10
        } else {
            VA_PROFILE_HEVC_MAIN
        };
        let config = dpy_ref.create_config(profile, VA_ENTRYPOINT_VLD)?;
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

#[derive(Clone, Copy)]
struct RefSlot {
    surface_id: u32,
    poc: i32,
}

/// Hardware-accelerated Linux VA-API HEVC (H.265) [`Decoder`].
pub struct VaApiHevcDecoder {
    nal_length_size: Option<usize>,
    sps_map: HashMap<u8, HevcSps>,
    pps_map: HashMap<u8, HevcPps>,
    gpu: Option<HevcGpuPipeline>,
    next_surface: usize,
    prev_poc_lsb: u32,
    prev_poc_msb: i32,
    dpb: VecDeque<RefSlot>,
    reorder_buf: Vec<(i32, VideoFrame)>,
    pending_frames: VecDeque<DecodedFrame>,
    time_base: TimeBase,
}

impl VaApiHevcDecoder {
    /// Creates a new VA-API HEVC decoder from container [`CodecParameters`].
    pub fn new(params: &CodecParameters) -> Result<Self> {
        let mut sps_map = HashMap::new();
        let mut pps_map = HashMap::new();
        let nal_length_size = parse_hvcc_extradata(&params.extra_data, &mut sps_map, &mut pps_map);
        let time_base = TimeBase::MICROSECONDS;
        Ok(Self {
            nal_length_size,
            sps_map,
            pps_map,
            gpu: None,
            next_surface: 0,
            prev_poc_lsb: 0,
            prev_poc_msb: 0,
            dpb: VecDeque::new(),
            reorder_buf: Vec::new(),
            pending_frames: VecDeque::new(),
            time_base,
        })
    }

    fn compute_poc(
        &mut self,
        nal_type: u8,
        temporal_id: u8,
        sh: &ParsedSliceHeader,
        sps: &HevcSps,
    ) -> i32 {
        if sh.is_idr {
            self.prev_poc_lsb = 0;
            self.prev_poc_msb = 0;
            return 0;
        }
        let max_poc_lsb = 1i32 << u32::from(sps.log2_max_poc_lsb);
        let curr_lsb = sh.poc_lsb as i32;
        let prev_lsb = self.prev_poc_lsb as i32;
        let poc_msb = if curr_lsb < prev_lsb && (prev_lsb - curr_lsb) >= max_poc_lsb / 2 {
            self.prev_poc_msb + max_poc_lsb
        } else if curr_lsb > prev_lsb && (curr_lsb - prev_lsb) > max_poc_lsb / 2 {
            self.prev_poc_msb - max_poc_lsb
        } else {
            self.prev_poc_msb
        };
        let poc = poc_msb + curr_lsb;
        // ITU-T H.265 §8.3.1: update prevTid0Pic only for TemporalId == 0 non-RASL/RADL/SLNR pictures.
        let is_slnr_or_rasl_radl = matches!(nal_type, 0 | 2 | 4 | 6 | 7 | 8 | 9);
        if temporal_id == 0 && !is_slnr_or_rasl_radl {
            self.prev_poc_lsb = sh.poc_lsb;
            self.prev_poc_msb = poc_msb;
        }
        poc
    }

    fn ensure_gpu(&mut self, sps: &HevcSps) -> Result<&HevcGpuPipeline> {
        let w = u32::from(sps.pic_width);
        let h = u32::from(sps.pic_height);
        let need_recreate = match &self.gpu {
            Some(g) => g.width != w || g.height != h,
            None => true,
        };
        if need_recreate {
            let main10 = sps.bit_depth_luma_minus8 > 0 || sps.bit_depth_chroma_minus8 > 0;
            self.gpu = Some(HevcGpuPipeline::new(w, h, main10)?);
            self.dpb.clear();
            self.next_surface = 0;
        }
        self.gpu
            .as_ref()
            .ok_or_else(|| MediaError::CodecError("VA-API HEVC pipeline unavailable".into()))
    }

    fn drain_reorder(&mut self, flush_all: bool) {
        self.reorder_buf.sort_by_key(|(poc, _)| *poc);
        let target = if flush_all { 0 } else { REORDER_DEPTH };
        while self.reorder_buf.len() > target {
            let (_, frame) = self.reorder_buf.remove(0);
            self.pending_frames.push_back(DecodedFrame::Video(frame));
        }
    }

    fn decode_slice_nal(
        &mut self,
        nal_type: u8,
        nal: &[u8],
        pts: Option<i64>,
        tb: TimeBase,
    ) -> Result<()> {
        let sh = parse_slice_header(nal_type, nal, &self.sps_map, &self.pps_map)?;
        let pps = self
            .pps_map
            .get(&sh.pps_id)
            .cloned()
            .ok_or_else(|| MediaError::InvalidData("HEVC missing PPS".into()))?;
        let sps = self
            .sps_map
            .get(&pps.sps_id)
            .cloned()
            .ok_or_else(|| MediaError::InvalidData("HEVC missing SPS".into()))?;

        let temporal_id = (nal[1] & 0x07).saturating_sub(1);
        let poc = self.compute_poc(nal_type, temporal_id, &sh, &sps);
        if sh.is_idr {
            self.drain_reorder(true);
            self.dpb.clear();
        }

        self.ensure_gpu(&sps)?;
        let surface_idx = self.next_surface % SURFACE_POOL_SIZE;
        self.next_surface = self.next_surface.wrapping_add(1);
        let dpb_snapshot: Vec<RefSlot> = self.dpb.iter().copied().collect();

        let frame = {
            let gpu = self
                .gpu
                .as_ref()
                .ok_or_else(|| MediaError::CodecError("VA-API HEVC pipeline unavailable".into()))?;
            let surface_id = gpu.surfaces.ids()[surface_idx];

            let mut pic = VaPictureParameterBufferHevc {
                curr_pic: VaPictureHevc {
                    picture_id: surface_id,
                    pic_order_cnt: poc,
                    flags: 0,
                    va_reserved: [0; 4],
                },
                pic_width_in_luma_samples: sps.pic_width,
                pic_height_in_luma_samples: sps.pic_height,
                sps_max_dec_pic_buffering_minus1: sps.sps_max_dec_pic_buffering_minus1,
                bit_depth_luma_minus8: sps.bit_depth_luma_minus8,
                bit_depth_chroma_minus8: sps.bit_depth_chroma_minus8,
                pcm_sample_bit_depth_luma_minus1: sps.pcm_sample_bit_depth_luma_minus1,
                pcm_sample_bit_depth_chroma_minus1: sps.pcm_sample_bit_depth_chroma_minus1,
                log2_min_luma_coding_block_size_minus3: sps.log2_min_cb_size_minus3,
                log2_diff_max_min_luma_coding_block_size: sps.log2_diff_max_min_cb_size,
                log2_min_transform_block_size_minus2: sps.log2_min_tb_size_minus2,
                log2_diff_max_min_transform_block_size: sps.log2_diff_max_min_tb_size,
                log2_min_pcm_luma_coding_block_size_minus3: sps.log2_min_pcm_cb_size_minus3,
                log2_diff_max_min_pcm_luma_coding_block_size: sps.log2_diff_max_min_pcm_cb_size,
                max_transform_hierarchy_depth_intra: sps.max_transform_hierarchy_depth_intra,
                max_transform_hierarchy_depth_inter: sps.max_transform_hierarchy_depth_inter,
                init_qp_minus26: pps.init_qp_minus26,
                diff_cu_qp_delta_depth: pps.diff_cu_qp_delta_depth,
                pps_cb_qp_offset: pps.cb_qp_offset,
                pps_cr_qp_offset: pps.cr_qp_offset,
                log2_parallel_merge_level_minus2: pps.log2_parallel_merge_level_minus2,
                num_tile_columns_minus1: pps.num_tile_columns_minus1,
                num_tile_rows_minus1: pps.num_tile_rows_minus1,
                column_width_minus1: pps.column_width_minus1,
                row_height_minus1: pps.row_height_minus1,
                log2_max_pic_order_cnt_lsb_minus4: sps.log2_max_poc_lsb.saturating_sub(4),
                num_short_term_ref_pic_sets: sps.st_rps.len() as u8,
                num_long_term_ref_pic_sps: sps.num_long_term_ref_pics_sps,
                num_ref_idx_l0_default_active_minus1: pps.num_ref_idx_l0_default_active_minus1,
                num_ref_idx_l1_default_active_minus1: pps.num_ref_idx_l1_default_active_minus1,
                pps_beta_offset_div2: pps.pps_beta_offset_div2,
                pps_tc_offset_div2: pps.pps_tc_offset_div2,
                num_extra_slice_header_bits: pps.num_extra_slice_header_bits,
                ..VaPictureParameterBufferHevc::default()
            };

            pic.pic_fields = u32::from(sps.chroma_format_idc & 0x03)
                | (u32::from(sps.separate_colour_plane_flag) << 2)
                | (u32::from(sps.pcm_enabled_flag) << 3)
                | (u32::from(sps.scaling_list_enabled_flag) << 4)
                | (u32::from(pps.transform_skip_enabled_flag) << 5)
                | (u32::from(sps.amp_enabled_flag) << 6)
                | (u32::from(sps.strong_intra_smoothing_enabled_flag) << 7)
                | (u32::from(pps.sign_data_hiding_enabled_flag) << 8)
                | (u32::from(pps.constrained_intra_pred_flag) << 9)
                | (u32::from(pps.cu_qp_delta_enabled_flag) << 10)
                | (u32::from(pps.weighted_pred_flag) << 11)
                | (u32::from(pps.weighted_bipred_flag) << 12)
                | (u32::from(pps.transquant_bypass_enabled_flag) << 13)
                | (u32::from(pps.tiles_enabled_flag) << 14)
                | (u32::from(pps.entropy_coding_sync_enabled_flag) << 15)
                | (u32::from(pps.pps_loop_filter_across_slices_enabled_flag) << 16)
                | (u32::from(pps.loop_filter_across_tiles_enabled_flag) << 17)
                | (u32::from(sps.pcm_loop_filter_disabled_flag) << 18);

            pic.slice_parsing_fields = u32::from(pps.lists_modification_present_flag)
                | (u32::from(sps.long_term_ref_pics_present_flag) << 1)
                | (u32::from(sps.temporal_mvp_enabled_flag) << 2)
                | (u32::from(pps.cabac_init_present_flag) << 3)
                | (u32::from(pps.output_flag_present_flag) << 4)
                | (u32::from(pps.dependent_slice_segments_enabled_flag) << 5)
                | (u32::from(pps.pps_slice_chroma_qp_offsets_present_flag) << 6)
                | (u32::from(sps.sample_adaptive_offset_enabled_flag) << 7)
                | (u32::from(pps.deblocking_filter_override_enabled_flag) << 8)
                | (u32::from(pps.pps_deblocking_filter_disabled_flag) << 9)
                | (u32::from(pps.slice_segment_header_extension_present_flag) << 10)
                | (u32::from(sh.is_rap) << 11)
                | (u32::from(sh.is_idr) << 12)
                | (u32::from(sh.slice_type == 2) << 13);

            // Populate DPB ReferenceFrames[15] and RefPicList0/1 per ITU-T H.265 §8.3.2 & §8.3.4.
            let mut ref_l0 = [0xFFu8; 15];
            let mut ref_l1 = [0xFFu8; 15];
            let mut dpb_flags = [0u32; 15];
            let mut st_curr_before: Vec<u8> = Vec::new();
            let mut st_curr_after: Vec<u8> = Vec::new();
            let find_dpb_idx = |target_poc: i32| -> Option<u8> {
                dpb_snapshot
                    .iter()
                    .take(15)
                    .position(|s| s.poc == target_poc)
                    .map(|p| p as u8)
            };
            if sh.slice_type != 2 {
                for (&d_poc, &used) in sh.rps.delta_poc_s0.iter().zip(sh.rps.used_s0.iter()) {
                    if used && let Some(idx) = find_dpb_idx(poc + d_poc) {
                        dpb_flags[usize::from(idx)] = VA_PICTURE_HEVC_RPS_ST_CURR_BEFORE;
                        st_curr_before.push(idx);
                    }
                }
                for (&d_poc, &used) in sh.rps.delta_poc_s1.iter().zip(sh.rps.used_s1.iter()) {
                    if used && let Some(idx) = find_dpb_idx(poc + d_poc) {
                        dpb_flags[usize::from(idx)] = VA_PICTURE_HEVC_RPS_ST_CURR_AFTER;
                        st_curr_after.push(idx);
                    }
                }
                // Fallback if slice arrived after seek before full RPS history
                if st_curr_before.is_empty() && st_curr_after.is_empty() {
                    let mut active = 0usize;
                    for (idx, slot) in dpb_snapshot.iter().take(15).enumerate() {
                        if active >= 8 {
                            break;
                        }
                        if slot.poc < poc {
                            dpb_flags[idx] = VA_PICTURE_HEVC_RPS_ST_CURR_BEFORE;
                            st_curr_before.push(idx as u8);
                            active += 1;
                        } else if slot.poc > poc {
                            dpb_flags[idx] = VA_PICTURE_HEVC_RPS_ST_CURR_AFTER;
                            st_curr_after.push(idx as u8);
                            active += 1;
                        }
                    }
                }
            }
            for (idx, slot) in dpb_snapshot.iter().take(15).enumerate() {
                pic.reference_frames[idx] = VaPictureHevc {
                    picture_id: slot.surface_id,
                    pic_order_cnt: slot.poc,
                    flags: dpb_flags[idx],
                    va_reserved: [0; 4],
                };
            }

            if sh.slice_type != 2 {
                let mut rpl_temp0: Vec<u8> = Vec::with_capacity(16);
                rpl_temp0.extend_from_slice(&st_curr_before);
                rpl_temp0.extend_from_slice(&st_curr_after);
                if !rpl_temp0.is_empty() {
                    let n0 = (usize::from(sh.num_ref_idx_l0_active_minus1) + 1).min(15);
                    for (i, slot) in ref_l0.iter_mut().enumerate().take(n0) {
                        let mapped = sh
                            .list_entry_l0
                            .as_ref()
                            .and_then(|v| v.get(i).copied())
                            .unwrap_or(i % rpl_temp0.len());
                        *slot = rpl_temp0[mapped % rpl_temp0.len()];
                    }
                }
                if sh.slice_type == 0 {
                    let mut rpl_temp1: Vec<u8> = Vec::with_capacity(16);
                    rpl_temp1.extend_from_slice(&st_curr_after);
                    rpl_temp1.extend_from_slice(&st_curr_before);
                    if !rpl_temp1.is_empty() {
                        let n1 = (usize::from(sh.num_ref_idx_l1_active_minus1) + 1).min(15);
                        for (i, slot) in ref_l1.iter_mut().enumerate().take(n1) {
                            let mapped = sh
                                .list_entry_l1
                                .as_ref()
                                .and_then(|v| v.get(i).copied())
                                .unwrap_or(i % rpl_temp1.len());
                            *slot = rpl_temp1[mapped % rpl_temp1.len()];
                        }
                    }
                }
            }

            let slice = VaSliceParameterBufferHevc {
                slice_data_size: nal.len() as u32,
                slice_data_offset: 0,
                slice_data_flag: VA_SLICE_DATA_FLAG_ALL,
                slice_data_byte_offset: sh.slice_data_byte_offset,
                slice_segment_address: sh.slice_segment_address,
                ref_pic_list: [ref_l0, ref_l1],
                long_slice_flags: 1u32 // LastSliceOfPic = 1
                    | (u32::from(sh.dependent_slice_segment_flag) << 1)
                    | (u32::from(sh.slice_type & 0x03) << 2)
                    | (u32::from(sh.slice_sao_luma_flag) << 6)
                    | (u32::from(sh.slice_sao_chroma_flag) << 7)
                    | (u32::from(sh.mvd_l1_zero_flag) << 8)
                    | (u32::from(sh.cabac_init_flag) << 9)
                    | (u32::from(sh.slice_temporal_mvp_enabled_flag) << 10)
                    | (u32::from(sh.slice_deblocking_filter_disabled_flag) << 11)
                    | (u32::from(sh.collocated_from_l0_flag) << 12)
                    | (u32::from(sh.slice_loop_filter_across_slices_enabled_flag) << 13),
                collocated_ref_idx: sh.collocated_ref_idx,
                num_ref_idx_l0_active_minus1: sh.num_ref_idx_l0_active_minus1,
                num_ref_idx_l1_active_minus1: sh.num_ref_idx_l1_active_minus1,
                slice_qp_delta: sh.slice_qp_delta,
                slice_cb_qp_offset: sh.slice_cb_qp_offset,
                slice_cr_qp_offset: sh.slice_cr_qp_offset,
                slice_beta_offset_div2: sh.slice_beta_offset_div2,
                slice_tc_offset_div2: sh.slice_tc_offset_div2,
                luma_log2_weight_denom: sh.luma_log2_weight_denom,
                delta_chroma_log2_weight_denom: sh.delta_chroma_log2_weight_denom,
                delta_luma_weight_l0: sh.delta_luma_weight_l0,
                luma_offset_l0: sh.luma_offset_l0,
                delta_chroma_weight_l0: sh.delta_chroma_weight_l0,
                chroma_offset_l0: sh.chroma_offset_l0,
                delta_luma_weight_l1: sh.delta_luma_weight_l1,
                luma_offset_l1: sh.luma_offset_l1,
                delta_chroma_weight_l1: sh.delta_chroma_weight_l1,
                chroma_offset_l1: sh.chroma_offset_l1,
                five_minus_max_num_merge_cand: sh.five_minus_max_num_merge_cand,
                slice_data_num_emu_prevn_bytes: sh.slice_data_num_emu_prevn_bytes,
                ..VaSliceParameterBufferHevc::default()
            };

            let pic_bytes = unsafe {
                std::slice::from_raw_parts(
                    std::ptr::from_ref(&pic).cast::<u8>(),
                    size_of::<VaPictureParameterBufferHevc>(),
                )
            };
            let slice_bytes = unsafe {
                std::slice::from_raw_parts(
                    std::ptr::from_ref(&slice).cast::<u8>(),
                    size_of::<VaSliceParameterBufferHevc>(),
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
                .create_buffer(VA_BUFFER_SLICE_DATA, nal.len(), 1, nal)?;

            let mut buf_ids = [pic_buf.raw_id(), slice_buf.raw_id(), data_buf.raw_id()];
            gpu.context.begin_picture(surface_id)?;
            gpu.context.render_buffers(&mut buf_ids)?;
            gpu.context.end_picture()?;
            gpu.context.sync_surface(surface_id)?;

            let image = gpu.context.derive_image(surface_id)?;
            let mut vf = image.read_yuv420p(tb)?;
            vf.info.pts = pts;
            vf.info.is_keyframe = sh.is_idr;
            (surface_id, vf)
        };

        self.dpb.push_front(RefSlot {
            surface_id: frame.0,
            poc,
        });
        while self.dpb.len() > SURFACE_POOL_SIZE - 2 {
            self.dpb.pop_back();
        }
        self.reorder_buf.push((poc, frame.1));
        self.drain_reorder(false);
        Ok(())
    }
}

impl Decoder for VaApiHevcDecoder {
    fn codec_id(&self) -> CodecId {
        CodecId::H265
    }

    fn send_packet(&mut self, packet: &Packet) -> Result<()> {
        let data = &packet.data;
        if data.is_empty() {
            return Ok(());
        }
        self.time_base = packet.time_base;
        let nals = if let Some(len_size) = self.nal_length_size {
            split_length_prefixed(data, len_size)
        } else {
            split_annex_b(data)
        };

        for nal in nals {
            if nal.len() < 2 {
                continue;
            }
            let nal_type = (nal[0] >> 1) & 0x3F;
            match nal_type {
                NAL_SPS => {
                    if let Ok(sps) = parse_hevc_sps(&nal[2..]) {
                        self.sps_map.insert(sps.sps_id, sps);
                    }
                }
                NAL_PPS => {
                    if let Ok(pps) = parse_hevc_pps(&nal[2..]) {
                        self.pps_map.insert(pps.pps_id, pps);
                    }
                }
                NAL_TRAIL_N..=NAL_RASL_R
                | NAL_BLA_W_LP
                | NAL_BLA_N_LP
                | NAL_IDR_W_RADL
                | NAL_IDR_N_LP
                | NAL_CRA_NUT => {
                    self.decode_slice_nal(nal_type, nal, packet.pts, packet.time_base)?;
                }
                _ => {}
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
        self.drain_reorder(true);
        self.dpb.clear();
        self.prev_poc_lsb = 0;
        self.prev_poc_msb = 0;
        Ok(())
    }

    fn reset(&mut self) {
        self.pending_frames.clear();
        self.reorder_buf.clear();
        self.dpb.clear();
        self.prev_poc_lsb = 0;
        self.prev_poc_msb = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hevc_abi_struct_sizes_match_libva() {
        assert_eq!(size_of::<VaPictureHevc>(), 28);
        assert_eq!(size_of::<VaPictureParameterBufferHevc>(), 604);
        assert_eq!(size_of::<VaSliceParameterBufferHevc>(), 264);
    }
}
