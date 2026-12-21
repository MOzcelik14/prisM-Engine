//! Linux VA-API hardware-accelerated H.264/AVC High Profile [`Encoder`].
//!
//! Drives Intel/Mesa `VAProfileH264High` (`VAEntrypointEncSliceLP` / `VAEntrypointEncSlice`)
//! in `CQP` mode with packed SPS/PPS/Slice headers, producing `avcC` extradata and
//! length-prefixed AVCC packets compatible with [`media_container::Mp4Muxer`] and
//! [`crate::h264::H264Decoder`].

#![allow(
    unsafe_code,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::similar_names,
    clippy::too_many_lines
)]

use std::collections::VecDeque;
use std::mem::{ManuallyDrop, size_of};

use media_core::{
    CodecId, CodecParameters, MediaError, Packet, PacketFlags, Rational, Result, StreamId,
    VideoParameters,
};
use media_video::VideoFrame;

use crate::bitwriter::BitWriter;
use crate::decoder::DecodedFrame;
use crate::encoder::Encoder;
use crate::vaapi::{
    VA_BUFFER_ENC_MISC_PARAMETER, VA_BUFFER_ENC_PACKED_HEADER_DATA,
    VA_BUFFER_ENC_PACKED_HEADER_PARAMETER, VA_BUFFER_ENC_PICTURE_PARAMETER,
    VA_BUFFER_ENC_SEQUENCE_PARAMETER, VA_BUFFER_ENC_SLICE_PARAMETER,
    VA_CONFIG_ATTRIB_ENC_PACKED_HEADERS, VA_CONFIG_ATTRIB_RATE_CONTROL, VA_CONFIG_ATTRIB_RT_FORMAT,
    VA_ENC_PACKED_HEADER_PICTURE, VA_ENC_PACKED_HEADER_SEQUENCE, VA_ENC_PACKED_HEADER_SLICE,
    VA_ENTRYPOINT_ENC_SLICE, VA_ENTRYPOINT_ENC_SLICE_LP, VA_INVALID_ID, VA_PROFILE_H264_HIGH,
    VA_RC_CQP, VA_RT_FORMAT_YUV420, VaApiConfig, VaApiContext, VaApiDisplay, VaApiSurfaces,
};

const SURFACE_POOL_SIZE: usize = 4;
const VA_PICTURE_H264_INVALID: u32 = 0x0000_0001;
const VA_PICTURE_H264_SHORT_TERM_REFERENCE: u32 = 0x0000_0008;

// ---------------------------------------------------------------------------
// Exact libva 1.20.0 C ABI structures for H.264 encoding
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy)]
struct VaPictureH264 {
    picture_id: u32,
    frame_idx: u32,
    flags: u32,
    top_field_order_cnt: i32,
    bottom_field_order_cnt: i32,
    va_reserved: [u32; 4],
}

impl Default for VaPictureH264 {
    fn default() -> Self {
        Self {
            picture_id: VA_INVALID_ID,
            frame_idx: 0,
            flags: VA_PICTURE_H264_INVALID,
            top_field_order_cnt: 0,
            bottom_field_order_cnt: 0,
            va_reserved: [0; 4],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VaEncSequenceParameterBufferH264 {
    seq_parameter_set_id: u8,
    level_idc: u8,
    intra_period: u32,
    intra_idr_period: u32,
    ip_period: u32,
    bits_per_second: u32,
    max_num_ref_frames: u32,
    picture_width_in_mbs: u16,
    picture_height_in_mbs: u16,
    seq_fields: u32,
    bit_depth_luma_minus8: u8,
    bit_depth_chroma_minus8: u8,
    num_ref_frames_in_pic_order_cnt_cycle: u8,
    offset_for_non_ref_pic: i32,
    offset_for_top_to_bottom_field: i32,
    offset_for_ref_frame: [i32; 256],
    frame_cropping_flag: u8,
    frame_crop_left_offset: u32,
    frame_crop_right_offset: u32,
    frame_crop_top_offset: u32,
    frame_crop_bottom_offset: u32,
    vui_parameters_present_flag: u8,
    vui_fields: u32,
    aspect_ratio_idc: u8,
    sar_width: u32,
    sar_height: u32,
    num_units_in_tick: u32,
    time_scale: u32,
    va_reserved: [u32; 4],
}

impl Default for VaEncSequenceParameterBufferH264 {
    fn default() -> Self {
        Self {
            seq_parameter_set_id: 0,
            level_idc: 41,
            intra_period: 30,
            intra_idr_period: 30,
            ip_period: 1,
            bits_per_second: 0,
            max_num_ref_frames: 1,
            picture_width_in_mbs: 0,
            picture_height_in_mbs: 0,
            seq_fields: 0,
            bit_depth_luma_minus8: 0,
            bit_depth_chroma_minus8: 0,
            num_ref_frames_in_pic_order_cnt_cycle: 0,
            offset_for_non_ref_pic: 0,
            offset_for_top_to_bottom_field: 0,
            offset_for_ref_frame: [0; 256],
            frame_cropping_flag: 0,
            frame_crop_left_offset: 0,
            frame_crop_right_offset: 0,
            frame_crop_top_offset: 0,
            frame_crop_bottom_offset: 0,
            vui_parameters_present_flag: 0,
            vui_fields: 0,
            aspect_ratio_idc: 0,
            sar_width: 0,
            sar_height: 0,
            num_units_in_tick: 0,
            time_scale: 0,
            va_reserved: [0; 4],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VaEncPictureParameterBufferH264 {
    curr_pic: VaPictureH264,
    reference_frames: [VaPictureH264; 16],
    coded_buf: u32,
    pic_parameter_set_id: u8,
    seq_parameter_set_id: u8,
    last_picture: u8,
    frame_num: u16,
    pic_init_qp: u8,
    num_ref_idx_l0_active_minus1: u8,
    num_ref_idx_l1_active_minus1: u8,
    chroma_qp_index_offset: i8,
    second_chroma_qp_index_offset: i8,
    pic_fields: u32,
    va_reserved: [u32; 4],
}

impl Default for VaEncPictureParameterBufferH264 {
    fn default() -> Self {
        Self {
            curr_pic: VaPictureH264::default(),
            reference_frames: [VaPictureH264::default(); 16],
            coded_buf: VA_INVALID_ID,
            pic_parameter_set_id: 0,
            seq_parameter_set_id: 0,
            last_picture: 0,
            frame_num: 0,
            pic_init_qp: 26,
            num_ref_idx_l0_active_minus1: 0,
            num_ref_idx_l1_active_minus1: 0,
            chroma_qp_index_offset: 0,
            second_chroma_qp_index_offset: 0,
            pic_fields: 0,
            va_reserved: [0; 4],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VaEncSliceParameterBufferH264 {
    macroblock_address: u32,
    num_macroblocks: u32,
    macroblock_info: u32,
    slice_type: u8,
    pic_parameter_set_id: u8,
    idr_pic_id: u16,
    pic_order_cnt_lsb: u16,
    delta_pic_order_cnt_bottom: i32,
    delta_pic_order_cnt: [i32; 2],
    direct_spatial_mv_pred_flag: u8,
    num_ref_idx_active_override_flag: u8,
    num_ref_idx_l0_active_minus1: u8,
    num_ref_idx_l1_active_minus1: u8,
    ref_pic_list_0: [VaPictureH264; 32],
    ref_pic_list_1: [VaPictureH264; 32],
    luma_log2_weight_denom: u8,
    chroma_log2_weight_denom: u8,
    luma_weight_l0_flag: u8,
    luma_weight_l0: [i16; 32],
    luma_offset_l0: [i16; 32],
    chroma_weight_l0_flag: u8,
    chroma_weight_l0: [[i16; 2]; 32],
    chroma_offset_l0: [[i16; 2]; 32],
    luma_weight_l1_flag: u8,
    luma_weight_l1: [i16; 32],
    luma_offset_l1: [i16; 32],
    chroma_weight_l1_flag: u8,
    chroma_weight_l1: [[i16; 2]; 32],
    chroma_offset_l1: [[i16; 2]; 32],
    cabac_init_idc: u8,
    slice_qp_delta: i8,
    disable_deblocking_filter_idc: u8,
    slice_alpha_c0_offset_div2: i8,
    slice_beta_offset_div2: i8,
    va_reserved: [u32; 4],
}

impl Default for VaEncSliceParameterBufferH264 {
    fn default() -> Self {
        Self {
            macroblock_address: 0,
            num_macroblocks: 0,
            macroblock_info: VA_INVALID_ID,
            slice_type: 2,
            pic_parameter_set_id: 0,
            idr_pic_id: 0,
            pic_order_cnt_lsb: 0,
            delta_pic_order_cnt_bottom: 0,
            delta_pic_order_cnt: [0; 2],
            direct_spatial_mv_pred_flag: 0,
            num_ref_idx_active_override_flag: 0,
            num_ref_idx_l0_active_minus1: 0,
            num_ref_idx_l1_active_minus1: 0,
            ref_pic_list_0: [VaPictureH264::default(); 32],
            ref_pic_list_1: [VaPictureH264::default(); 32],
            luma_log2_weight_denom: 0,
            chroma_log2_weight_denom: 0,
            luma_weight_l0_flag: 0,
            luma_weight_l0: [0; 32],
            luma_offset_l0: [0; 32],
            chroma_weight_l0_flag: 0,
            chroma_weight_l0: [[0; 2]; 32],
            chroma_offset_l0: [[0; 2]; 32],
            luma_weight_l1_flag: 0,
            luma_weight_l1: [0; 32],
            luma_offset_l1: [0; 32],
            chroma_weight_l1_flag: 0,
            chroma_weight_l1: [[0; 2]; 32],
            chroma_offset_l1: [[0; 2]; 32],
            cabac_init_idc: 0,
            slice_qp_delta: 0,
            disable_deblocking_filter_idc: 0,
            slice_alpha_c0_offset_div2: 0,
            slice_beta_offset_div2: 0,
            va_reserved: [0; 4],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VaEncPackedHeaderParameterBuffer {
    header_type: u32,
    bit_length: u32,
    has_emulation_bytes: u8,
    va_reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VaEncMiscFrameRateBuffer {
    misc_type: u32,
    framerate: u32,
    va_reserved: [u32; 4],
}

const _: () = {
    assert!(size_of::<VaPictureH264>() == 36);
    assert!(size_of::<VaEncSequenceParameterBufferH264>() == 1132);
    assert!(size_of::<VaEncPictureParameterBufferH264>() == 648);
    assert!(size_of::<VaEncSliceParameterBufferH264>() == 3140);
    assert!(size_of::<VaEncPackedHeaderParameterBuffer>() == 28);
    assert!(size_of::<VaEncMiscFrameRateBuffer>() == 24);
};

// ---------------------------------------------------------------------------
// H.264 RBSP / Annex B / AVCC header builders
// ---------------------------------------------------------------------------

fn build_sps_nal(width: u32, height: u32, mb_w: usize, mb_h: usize) -> Vec<u8> {
    let mut bw = BitWriter::new();
    bw.write_bits(100, 8); // profile_idc = High
    bw.write_bits(0, 8); // constraint_set flags
    bw.write_bits(41, 8); // level_idc = 4.1
    bw.write_ue(0); // seq_parameter_set_id
    bw.write_ue(1); // chroma_format_idc = 1 (4:2:0)
    bw.write_ue(0); // bit_depth_luma_minus8
    bw.write_ue(0); // bit_depth_chroma_minus8
    bw.write_bit(false); // qpprime_y_zero_transform_bypass_flag
    bw.write_bit(false); // seq_scaling_matrix_present_flag
    bw.write_ue(4); // log2_max_frame_num_minus4 (max_frame_num = 256)
    bw.write_ue(2); // pic_order_cnt_type = 2
    bw.write_ue(1); // max_num_ref_frames = 1
    bw.write_bit(false); // gaps_in_frame_num_value_allowed_flag
    bw.write_ue(mb_w.saturating_sub(1) as u32);
    bw.write_ue(mb_h.saturating_sub(1) as u32);
    bw.write_bit(true); // frame_mbs_only_flag
    bw.write_bit(true); // direct_8x8_inference_flag

    let crop_right = (mb_w * 16).saturating_sub(width as usize) / 2;
    let crop_bottom = (mb_h * 16).saturating_sub(height as usize) / 2;
    let has_crop = crop_right > 0 || crop_bottom > 0;
    bw.write_bit(has_crop);
    if has_crop {
        bw.write_ue(0);
        bw.write_ue(crop_right as u32);
        bw.write_ue(0);
        bw.write_ue(crop_bottom as u32);
    }
    bw.write_bit(false); // vui_parameters_present_flag
    bw.write_rbsp_trailing_bits();

    BitWriter::rbsp_to_nal(0x67, &bw.into_bytes())
}

fn build_pps_nal() -> Vec<u8> {
    let mut bw = BitWriter::new();
    bw.write_ue(0); // pic_parameter_set_id
    bw.write_ue(0); // seq_parameter_set_id
    bw.write_bit(true); // entropy_coding_mode_flag = CABAC
    bw.write_bit(false); // bottom_field_pic_order_in_frame_present_flag
    bw.write_ue(0); // num_slice_groups_minus1
    bw.write_ue(0); // num_ref_idx_l0_default_active_minus1
    bw.write_ue(0); // num_ref_idx_l1_default_active_minus1
    bw.write_bit(false); // weighted_pred_flag
    bw.write_bits(0, 2); // weighted_bipred_idc
    bw.write_se(0); // pic_init_qp_minus26
    bw.write_se(0); // pic_init_qs_minus26
    bw.write_se(0); // chroma_qp_index_offset
    bw.write_bit(true); // deblocking_filter_control_present_flag
    bw.write_bit(false); // constrained_intra_pred_flag
    bw.write_bit(false); // redundant_pic_cnt_present_flag
    bw.write_bit(true); // transform_8x8_mode_flag
    bw.write_bit(false); // pic_scaling_matrix_present_flag
    bw.write_se(0); // second_chroma_qp_index_offset
    bw.write_rbsp_trailing_bits();

    BitWriter::rbsp_to_nal(0x68, &bw.into_bytes())
}

fn build_packed_slice_header(
    is_idr: bool,
    frame_num: u16,
    idr_pic_id: u16,
    slice_qp_delta: i8,
) -> (Vec<u8>, u32) {
    let mut bw = BitWriter::new();
    // 4-byte Annex B start code + NAL header
    bw.write_bits(0x0000_0001, 32);
    let nal_hdr = if is_idr { 0x65 } else { 0x41 };
    bw.write_bits(nal_hdr, 8);

    bw.write_ue(0); // first_mb_in_slice
    bw.write_ue(if is_idr { 7 } else { 5 }); // slice_type: 7=I, 5=P
    bw.write_ue(0); // pic_parameter_set_id
    bw.write_bits(u32::from(frame_num & 0xFF), 8); // log2_max_frame_num_minus4 = 4 => 8 bits
    if is_idr {
        bw.write_ue(u32::from(idr_pic_id));
        bw.write_bit(false); // no_output_of_prior_pics_flag
        bw.write_bit(false); // long_term_reference_flag
    } else {
        bw.write_bit(false); // num_ref_idx_active_override_flag
        bw.write_bit(false); // ref_pic_list_modification_flag_l0
        bw.write_bit(false); // adaptive_ref_pic_marking_mode_flag
    }
    if !is_idr {
        bw.write_ue(0); // cabac_init_idc
    }
    bw.write_se(i32::from(slice_qp_delta));
    bw.write_ue(0); // disable_deblocking_filter_idc
    bw.write_se(0); // slice_alpha_c0_offset_div2
    bw.write_se(0); // slice_beta_offset_div2

    let bit_length = bw.bit_len() as u32;
    let bytes = bw.into_bytes();
    (bytes, bit_length)
}

fn wrap_annex_b(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + nal.len());
    out.extend_from_slice(&[0, 0, 0, 1]);
    out.extend_from_slice(nal);
    out
}

fn build_avcc_from_sps_pps(sps: &[u8], pps: &[u8]) -> Vec<u8> {
    let mut avcc = Vec::with_capacity(11 + sps.len() + pps.len());
    avcc.push(1);
    avcc.push(*sps.get(1).unwrap_or(&100));
    avcc.push(*sps.get(2).unwrap_or(&0));
    avcc.push(*sps.get(3).unwrap_or(&41));
    avcc.push(0xFF); // 4-byte NALU lengths
    avcc.push(0xE1); // 1 SPS
    avcc.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    avcc.extend_from_slice(sps);
    avcc.push(1); // 1 PPS
    avcc.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    avcc.extend_from_slice(pps);
    avcc
}

fn annex_b_to_avcc_packet(annex_b: &[u8]) -> Vec<u8> {
    let mut nals = Vec::new();
    let mut i = 0usize;
    let mut start = None;
    while i + 2 < annex_b.len() {
        let sc = if annex_b[i] == 0 && annex_b[i + 1] == 0 && annex_b[i + 2] == 1 {
            Some(3)
        } else if i + 3 < annex_b.len()
            && annex_b[i] == 0
            && annex_b[i + 1] == 0
            && annex_b[i + 2] == 0
            && annex_b[i + 3] == 1
        {
            Some(4)
        } else {
            None
        };
        if let Some(len) = sc {
            if let Some(s) = start
                && s < i
            {
                nals.push(&annex_b[s..i]);
            }
            i += len;
            start = Some(i);
            continue;
        }
        i += 1;
    }
    if let Some(s) = start
        && s < annex_b.len()
    {
        nals.push(&annex_b[s..]);
    }

    let mut out = Vec::with_capacity(annex_b.len());
    for nal in nals {
        if nal.is_empty() {
            continue;
        }
        let nal_type = nal[0] & 0x1F;
        // Skip SPS/PPS inside packet payload (they are already in `avcC` extradata).
        if nal_type == 7 || nal_type == 8 {
            continue;
        }
        out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
        out.extend_from_slice(nal);
    }
    out
}

// ---------------------------------------------------------------------------
// VA-API GPU pipeline & Encoder
// ---------------------------------------------------------------------------

struct EncGpuPipeline {
    context: ManuallyDrop<VaApiContext<'static>>,
    surfaces: ManuallyDrop<VaApiSurfaces<'static>>,
    config: ManuallyDrop<VaApiConfig<'static>>,
    display: *mut VaApiDisplay,
}

unsafe impl Send for EncGpuPipeline {}

impl Drop for EncGpuPipeline {
    fn drop(&mut self) {
        unsafe {
            ManuallyDrop::drop(&mut self.context);
            ManuallyDrop::drop(&mut self.surfaces);
            ManuallyDrop::drop(&mut self.config);
            drop(Box::from_raw(self.display));
        }
    }
}

impl EncGpuPipeline {
    fn new(coded_w: u32, coded_h: u32) -> Result<Self> {
        let dpy_ptr = Box::into_raw(Box::new(VaApiDisplay::open_default()?));
        let dpy_ref: &'static VaApiDisplay = unsafe { &*dpy_ptr };
        let attribs = [
            (VA_CONFIG_ATTRIB_RT_FORMAT, VA_RT_FORMAT_YUV420),
            (VA_CONFIG_ATTRIB_RATE_CONTROL, VA_RC_CQP),
            (
                VA_CONFIG_ATTRIB_ENC_PACKED_HEADERS,
                VA_ENC_PACKED_HEADER_SEQUENCE
                    | VA_ENC_PACKED_HEADER_PICTURE
                    | VA_ENC_PACKED_HEADER_SLICE,
            ),
        ];
        let config = dpy_ref
            .create_config_with_attribs(VA_PROFILE_H264_HIGH, VA_ENTRYPOINT_ENC_SLICE_LP, &attribs)
            .or_else(|_| {
                dpy_ref.create_config_with_attribs(
                    VA_PROFILE_H264_HIGH,
                    VA_ENTRYPOINT_ENC_SLICE,
                    &attribs,
                )
            })?;
        let surfaces = dpy_ref.create_surfaces(coded_w, coded_h, SURFACE_POOL_SIZE)?;
        let context = VaApiContext::new(dpy_ref, &config, coded_w, coded_h, &surfaces)?;
        Ok(Self {
            context: ManuallyDrop::new(context),
            surfaces: ManuallyDrop::new(surfaces),
            config: ManuallyDrop::new(config),
            display: dpy_ptr,
        })
    }
}

/// Configuration for [`VaApiH264Encoder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VaApiH264EncoderConfig {
    /// Target frame width in pixels.
    pub width: u32,
    /// Target frame height in pixels.
    pub height: u32,
    /// Constant quantization parameter (`0..=51`, default `24`).
    pub qp: u8,
    /// Maximum frames between IDR keyframes (default `30`).
    pub keyframe_interval: u32,
    /// Nominal frame rate numerator (default `30`).
    pub fps_num: u32,
    /// Nominal frame rate denominator (default `1`).
    pub fps_den: u32,
}

impl VaApiH264EncoderConfig {
    /// Creates a default High-Profile CQP configuration.
    pub const fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            qp: 24,
            keyframe_interval: 30,
            fps_num: 30,
            fps_den: 1,
        }
    }
}

/// Hardware-accelerated Linux VA-API H.264/AVC High Profile [`Encoder`].
pub struct VaApiH264Encoder {
    config: VaApiH264EncoderConfig,
    mb_w: usize,
    mb_h: usize,
    sps_nal: Vec<u8>,
    pps_nal: Vec<u8>,
    avcc: Vec<u8>,
    gpu: EncGpuPipeline,
    frame_index: u64,
    frame_num: u16,
    idr_pic_id: u16,
    prev_ref_surface: Option<(u32, u32, i32)>,
    pending: VecDeque<Packet>,
    flushed: bool,
}

impl VaApiH264Encoder {
    /// Creates and initializes a VA-API H.264 encoder on the default DRM device.
    pub fn new(config: VaApiH264EncoderConfig) -> Result<Self> {
        if config.width == 0 || config.height == 0 {
            return Err(MediaError::InvalidDimensions {
                width: config.width,
                height: config.height,
            });
        }
        let mb_w = (config.width as usize).div_ceil(16);
        let mb_h = (config.height as usize).div_ceil(16);
        let coded_w = (mb_w * 16) as u32;
        let coded_h = (mb_h * 16) as u32;

        let sps_nal = build_sps_nal(config.width, config.height, mb_w, mb_h);
        let pps_nal = build_pps_nal();
        let avcc = build_avcc_from_sps_pps(&sps_nal, &pps_nal);
        let gpu = EncGpuPipeline::new(coded_w, coded_h)?;

        Ok(Self {
            config: VaApiH264EncoderConfig {
                qp: config.qp.min(51),
                keyframe_interval: config.keyframe_interval.max(1),
                fps_num: config.fps_num.max(1),
                fps_den: config.fps_den.max(1),
                ..config
            },
            mb_w,
            mb_h,
            sps_nal,
            pps_nal,
            avcc,
            gpu,
            frame_index: 0,
            frame_num: 0,
            idr_pic_id: 0,
            prev_ref_surface: None,
            pending: VecDeque::new(),
            flushed: false,
        })
    }

    /// Returns the `avcC` extradata bytes suitable for MP4/MKV muxers.
    pub fn extra_data(&self) -> &[u8] {
        &self.avcc
    }

    /// Returns [`CodecParameters`] describing this encoder's output stream.
    pub fn codec_parameters(&self) -> CodecParameters {
        let mut params = CodecParameters::new(CodecId::H264);
        params.extra_data.clone_from(&self.avcc);
        params.video = Some(VideoParameters {
            width: self.config.width,
            height: self.config.height,
            frame_rate: Rational::new(self.config.fps_num, self.config.fps_den).ok(),
        });
        params
    }

    fn encode_video_frame(&mut self, vf: &VideoFrame) -> Result<()> {
        if vf.width != self.config.width || vf.height != self.config.height {
            return Err(MediaError::InvalidDimensions {
                width: vf.width,
                height: vf.height,
            });
        }
        let slot = (self.frame_index as usize) % SURFACE_POOL_SIZE;
        let surface_id = self.gpu.surfaces.ids()[slot];
        let recon_slot = ((self.frame_index as usize) + 2) % SURFACE_POOL_SIZE;
        let recon_id = self.gpu.surfaces.ids()[recon_slot];

        // Upload Yuv420p directly into the GPU NV12 surface.
        let img = self.gpu.context.derive_image(surface_id)?;
        img.write_yuv420p(vf)?;
        drop(img);

        let is_idr = self.frame_index == 0
            || (self.frame_index % u64::from(self.config.keyframe_interval)) == 0
            || self.prev_ref_surface.is_none();
        if is_idr {
            self.frame_num = 0;
        }
        let poc = (i32::from(self.frame_num) * 2) & 0x7FFF_FFFF;

        let coded_buf_size = (self.mb_w * self.mb_h * 256).max(128 * 1024);
        let coded_buf = self.gpu.context.create_coded_buffer(coded_buf_size)?;

        let mut bufs_to_render = Vec::with_capacity(8);
        // Sequence + Picture + Misc buffers on IDR
        let seq_buf;
        let packed_sps_param;
        let packed_sps_data;
        let packed_pps_param;
        let packed_pps_data;
        let fr_buf;

        if is_idr {
            let crop_right =
                ((self.mb_w * 16).saturating_sub(self.config.width as usize) / 2) as u32;
            let crop_bottom =
                ((self.mb_h * 16).saturating_sub(self.config.height as usize) / 2) as u32;
            let seq = VaEncSequenceParameterBufferH264 {
                seq_parameter_set_id: 0,
                level_idc: 41,
                intra_period: self.config.keyframe_interval,
                intra_idr_period: self.config.keyframe_interval,
                ip_period: 1,
                bits_per_second: 0,
                max_num_ref_frames: 1,
                picture_width_in_mbs: self.mb_w as u16,
                picture_height_in_mbs: self.mb_h as u16,
                seq_fields: 1u32 // chroma_format_idc = 1 (bits 0..2)
                    | (1 << 2) // frame_mbs_only_flag = 1
                    | (1 << 5) // direct_8x8_inference_flag = 1
                    | (4 << 6) // log2_max_frame_num_minus4 = 4
                    | (2 << 10), // pic_order_cnt_type = 2
                frame_cropping_flag: u8::from(crop_right > 0 || crop_bottom > 0),
                frame_crop_right_offset: crop_right,
                frame_crop_bottom_offset: crop_bottom,
                num_units_in_tick: self.config.fps_den,
                time_scale: self.config.fps_num.saturating_mul(2),
                ..VaEncSequenceParameterBufferH264::default()
            };
            let seq_bytes = unsafe {
                std::slice::from_raw_parts(
                    std::ptr::from_ref(&seq).cast::<u8>(),
                    size_of::<VaEncSequenceParameterBufferH264>(),
                )
            };
            seq_buf = self.gpu.context.create_buffer(
                VA_BUFFER_ENC_SEQUENCE_PARAMETER,
                seq_bytes.len(),
                1,
                seq_bytes,
            )?;
            bufs_to_render.push(seq_buf.raw_id());

            let fps_packed =
                (self.config.fps_num & 0xFFFF) | ((self.config.fps_den & 0xFFFF) << 16);
            let fr = VaEncMiscFrameRateBuffer {
                misc_type: 0, // VAEncMiscParameterTypeFrameRate
                framerate: fps_packed,
                va_reserved: [0; 4],
            };
            let fr_bytes = unsafe {
                std::slice::from_raw_parts(
                    std::ptr::from_ref(&fr).cast::<u8>(),
                    size_of::<VaEncMiscFrameRateBuffer>(),
                )
            };
            fr_buf = self.gpu.context.create_buffer(
                VA_BUFFER_ENC_MISC_PARAMETER,
                fr_bytes.len(),
                1,
                fr_bytes,
            )?;
            bufs_to_render.push(fr_buf.raw_id());

            let sps_annex = wrap_annex_b(&self.sps_nal);
            let sps_hdr = VaEncPackedHeaderParameterBuffer {
                header_type: 1, // VAEncPackedHeaderSequence
                bit_length: (sps_annex.len() * 8) as u32,
                has_emulation_bytes: 0,
                va_reserved: [0; 4],
            };
            let sps_hdr_bytes = unsafe {
                std::slice::from_raw_parts(
                    std::ptr::from_ref(&sps_hdr).cast::<u8>(),
                    size_of::<VaEncPackedHeaderParameterBuffer>(),
                )
            };
            packed_sps_param = self.gpu.context.create_buffer(
                VA_BUFFER_ENC_PACKED_HEADER_PARAMETER,
                sps_hdr_bytes.len(),
                1,
                sps_hdr_bytes,
            )?;
            packed_sps_data = self.gpu.context.create_buffer(
                VA_BUFFER_ENC_PACKED_HEADER_DATA,
                sps_annex.len(),
                1,
                &sps_annex,
            )?;
            bufs_to_render.push(packed_sps_param.raw_id());
            bufs_to_render.push(packed_sps_data.raw_id());

            let pps_annex = wrap_annex_b(&self.pps_nal);
            let pps_hdr = VaEncPackedHeaderParameterBuffer {
                header_type: 2, // VAEncPackedHeaderPicture
                bit_length: (pps_annex.len() * 8) as u32,
                has_emulation_bytes: 0,
                va_reserved: [0; 4],
            };
            let pps_hdr_bytes = unsafe {
                std::slice::from_raw_parts(
                    std::ptr::from_ref(&pps_hdr).cast::<u8>(),
                    size_of::<VaEncPackedHeaderParameterBuffer>(),
                )
            };
            packed_pps_param = self.gpu.context.create_buffer(
                VA_BUFFER_ENC_PACKED_HEADER_PARAMETER,
                pps_hdr_bytes.len(),
                1,
                pps_hdr_bytes,
            )?;
            packed_pps_data = self.gpu.context.create_buffer(
                VA_BUFFER_ENC_PACKED_HEADER_DATA,
                pps_annex.len(),
                1,
                &pps_annex,
            )?;
            bufs_to_render.push(packed_pps_param.raw_id());
            bufs_to_render.push(packed_pps_data.raw_id());
        }

        let mut pic = VaEncPictureParameterBufferH264 {
            curr_pic: VaPictureH264 {
                picture_id: recon_id,
                frame_idx: u32::from(self.frame_num),
                flags: VA_PICTURE_H264_SHORT_TERM_REFERENCE,
                top_field_order_cnt: poc,
                bottom_field_order_cnt: poc,
                va_reserved: [0; 4],
            },
            coded_buf: coded_buf.raw_id(),
            pic_parameter_set_id: 0,
            seq_parameter_set_id: 0,
            last_picture: 0,
            frame_num: self.frame_num,
            pic_init_qp: 26,
            num_ref_idx_l0_active_minus1: 0,
            num_ref_idx_l1_active_minus1: 0,
            pic_fields: u32::from(is_idr) // idr_pic_flag (bit 0)
                | (1 << 1) // reference_pic_flag = 1 (bits 1..3)
                | (1 << 3) // entropy_coding_mode_flag = CABAC (bit 3)
                | (1 << 8) // transform_8x8_mode_flag = 1 (bit 8)
                | (1 << 9), // deblocking_filter_control_present_flag = 1 (bit 9)
            ..VaEncPictureParameterBufferH264::default()
        };

        let mut slice = VaEncSliceParameterBufferH264 {
            macroblock_address: 0,
            num_macroblocks: (self.mb_w * self.mb_h) as u32,
            macroblock_info: VA_INVALID_ID,
            slice_type: if is_idr { 2 } else { 0 }, // 2=I, 0=P
            pic_parameter_set_id: 0,
            idr_pic_id: self.idr_pic_id,
            slice_qp_delta: (self.config.qp as i8) - 26,
            ..VaEncSliceParameterBufferH264::default()
        };

        if !is_idr && let Some((ref_id, ref_fnum, ref_poc)) = self.prev_ref_surface {
            let ref_pic = VaPictureH264 {
                picture_id: ref_id,
                frame_idx: ref_fnum,
                flags: VA_PICTURE_H264_SHORT_TERM_REFERENCE,
                top_field_order_cnt: ref_poc,
                bottom_field_order_cnt: ref_poc,
                va_reserved: [0; 4],
            };
            pic.reference_frames[0] = ref_pic;
            slice.ref_pic_list_0[0] = ref_pic;
        }

        let pic_bytes = unsafe {
            std::slice::from_raw_parts(
                std::ptr::from_ref(&pic).cast::<u8>(),
                size_of::<VaEncPictureParameterBufferH264>(),
            )
        };
        let slice_bytes = unsafe {
            std::slice::from_raw_parts(
                std::ptr::from_ref(&slice).cast::<u8>(),
                size_of::<VaEncSliceParameterBufferH264>(),
            )
        };
        let pic_buf = self.gpu.context.create_buffer(
            VA_BUFFER_ENC_PICTURE_PARAMETER,
            pic_bytes.len(),
            1,
            pic_bytes,
        )?;
        let slice_buf = self.gpu.context.create_buffer(
            VA_BUFFER_ENC_SLICE_PARAMETER,
            slice_bytes.len(),
            1,
            slice_bytes,
        )?;
        bufs_to_render.push(pic_buf.raw_id());
        bufs_to_render.push(slice_buf.raw_id());

        let (slice_hdr_bytes, slice_hdr_bits) = build_packed_slice_header(
            is_idr,
            self.frame_num,
            self.idr_pic_id,
            slice.slice_qp_delta,
        );
        let packed_slice_param = VaEncPackedHeaderParameterBuffer {
            header_type: 3, // VAEncPackedHeaderSlice
            bit_length: slice_hdr_bits,
            has_emulation_bytes: 0,
            va_reserved: [0; 4],
        };
        let psp_bytes = unsafe {
            std::slice::from_raw_parts(
                std::ptr::from_ref(&packed_slice_param).cast::<u8>(),
                size_of::<VaEncPackedHeaderParameterBuffer>(),
            )
        };
        let packed_slice_param_buf = self.gpu.context.create_buffer(
            VA_BUFFER_ENC_PACKED_HEADER_PARAMETER,
            psp_bytes.len(),
            1,
            psp_bytes,
        )?;
        let packed_slice_data_buf = self.gpu.context.create_buffer(
            VA_BUFFER_ENC_PACKED_HEADER_DATA,
            slice_hdr_bytes.len(),
            1,
            &slice_hdr_bytes,
        )?;
        bufs_to_render.push(packed_slice_param_buf.raw_id());
        bufs_to_render.push(packed_slice_data_buf.raw_id());

        self.gpu.context.begin_picture(surface_id)?;
        self.gpu.context.render_buffers(&mut bufs_to_render)?;
        self.gpu.context.end_picture()?;
        self.gpu.context.sync_surface(surface_id)?;

        let annex_b = self.gpu.context.read_coded_buffer(&coded_buf)?;
        let avcc_payload = annex_b_to_avcc_packet(&annex_b);

        let mut pkt = Packet::new(StreamId(0), avcc_payload, vf.info.time_base);
        pkt.pts = vf.info.pts;
        pkt.dts = vf.info.pts;
        pkt.duration = vf.info.duration;
        if is_idr {
            pkt.flags = PacketFlags::KEYFRAME;
            self.idr_pic_id = self.idr_pic_id.wrapping_add(1);
        }
        self.pending.push_back(pkt);

        self.prev_ref_surface = Some((recon_id, u32::from(self.frame_num), poc));
        self.frame_num = self.frame_num.wrapping_add(1) & 0xFF;
        self.frame_index = self.frame_index.wrapping_add(1);
        Ok(())
    }
}

impl Encoder for VaApiH264Encoder {
    fn codec_id(&self) -> CodecId {
        CodecId::H264
    }

    fn send_frame(&mut self, frame: &DecodedFrame) -> Result<()> {
        if self.flushed {
            return Err(MediaError::InvalidData(
                "cannot send frame after flush".to_owned(),
            ));
        }
        match frame {
            DecodedFrame::Video(vf) => self.encode_video_frame(vf),
            DecodedFrame::Audio(_) => Err(MediaError::UnsupportedFormat(
                "VaApiH264Encoder only accepts video frames".to_owned(),
            )),
        }
    }

    fn receive_packet(&mut self) -> Result<Packet> {
        if let Some(pkt) = self.pending.pop_front() {
            return Ok(pkt);
        }
        if self.flushed {
            Err(MediaError::EndOfStream)
        } else {
            Err(MediaError::NeedMoreData)
        }
    }

    fn flush(&mut self) -> Result<()> {
        self.flushed = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decoder::Decoder;
    use crate::h264::H264Decoder;
    use media_core::{FrameInfo, TimeBase};
    use media_video::PixelFormat;

    #[test]
    fn vaapi_h264_enc_abi_struct_sizes() {
        assert_eq!(size_of::<VaPictureH264>(), 36);
        assert_eq!(size_of::<VaEncSequenceParameterBufferH264>(), 1132);
        assert_eq!(size_of::<VaEncPictureParameterBufferH264>(), 648);
        assert_eq!(size_of::<VaEncSliceParameterBufferH264>(), 3140);
        assert_eq!(size_of::<VaEncPackedHeaderParameterBuffer>(), 28);
        assert_eq!(size_of::<VaEncMiscFrameRateBuffer>(), 24);
    }

    #[test]
    fn vaapi_h264_encodes_and_roundtrips_with_software_decoder_on_live_gpu() {
        if !std::path::Path::new("/dev/dri/renderD128").exists() {
            return;
        }
        let w = 320u32;
        let h = 240u32;
        let mut cfg = VaApiH264EncoderConfig::new(w, h);
        cfg.keyframe_interval = 5;
        let mut enc = VaApiH264Encoder::new(cfg).expect("create VaApiH264Encoder");
        let params = enc.codec_parameters();
        let mut dec = H264Decoder::new(&params).expect("create software H264Decoder");

        let tb = TimeBase::new(1, 30).expect("tb");
        let mut packets = Vec::new();
        for idx in 0..10i64 {
            let mut info = FrameInfo::new(tb);
            info.pts = Some(idx);
            info.duration = Some(1);
            let mut vf = VideoFrame::allocate(w, h, PixelFormat::Yuv420p, info).expect("alloc");
            {
                let y = vf.buffer.planes_mut()[0].data_mut();
                for (i, b) in y.iter_mut().enumerate() {
                    *b = ((i + (idx as usize) * 17) & 0xFF) as u8;
                }
            }
            enc.send_frame(&DecodedFrame::Video(vf))
                .expect("send_frame to VA-API encoder");
            while let Ok(pkt) = enc.receive_packet() {
                packets.push(pkt);
            }
        }
        enc.flush().expect("flush");
        while let Ok(pkt) = enc.receive_packet() {
            packets.push(pkt);
        }

        assert_eq!(packets.len(), 10);
        assert!(packets[0].is_keyframe());
        assert!(packets[5].is_keyframe());

        let mut decoded_frames = 0usize;
        for pkt in &packets {
            dec.send_packet(pkt).expect("software decode GPU packet");
            while let Ok(DecodedFrame::Video(vf)) = dec.receive_frame() {
                assert_eq!(vf.width, w);
                assert_eq!(vf.height, h);
                decoded_frames += 1;
            }
        }
        dec.flush().expect("dec flush");
        while let Ok(DecodedFrame::Video(vf)) = dec.receive_frame() {
            assert_eq!(vf.width, w);
            assert_eq!(vf.height, h);
            decoded_frames += 1;
        }
        assert_eq!(decoded_frames, 10);
    }
}
