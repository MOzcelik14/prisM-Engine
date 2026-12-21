//! Native Linux VA-API H.264/AVC hardware [`Decoder`] (`--features vaapi`).
//!
//! Parses H.264 SPS/PPS/slice headers in Rust and submits `VAPictureParameterBufferH264`,
//! `VAIQMatrixBufferH264`, `VASliceParameterBufferH264`, and raw slice bytes directly to
//! `libva-drm` (`Intel iHD` / `AMD radeonsi` / etc.).

#![allow(
    unsafe_code,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss
)]

use std::collections::{HashMap, VecDeque};

use media_core::{CodecId, CodecParameters, MediaError, Packet, Result, TimeBase};
use media_io::BitReader;
use media_video::VideoFrame;

use crate::decoder::{DecodedFrame, Decoder};
use crate::h264::nal::{
    AvccConfig, NalUnitType, remove_emulation_prevention_bytes, split_annex_b_nalus,
    split_avcc_nalus,
};
use crate::h264::pps::PictureParameterSet;
use crate::h264::slice::{SliceHeader, SliceType};
use crate::h264::sps::SequenceParameterSet;
use crate::vaapi::{
    VA_BUFFER_IQ_MATRIX, VA_BUFFER_PICTURE_PARAMETER, VA_BUFFER_SLICE_DATA,
    VA_BUFFER_SLICE_PARAMETER, VA_ENTRYPOINT_VLD, VA_INVALID_ID, VA_PROFILE_H264_HIGH,
    VA_PROFILE_H264_MAIN, VaApiConfig, VaApiContext, VaApiDisplay, VaApiSurfaces,
};

const VA_PADDING_LOW: usize = 4;
const VA_PADDING_MEDIUM: usize = 8;

const VA_PICTURE_H264_INVALID: u32 = 0x0000_0001;
const VA_PICTURE_H264_SHORT_TERM_REFERENCE: u32 = 0x0000_0008;

const SURFACE_POOL_SIZE: usize = 17;
const REORDER_DEPTH: usize = 2;

#[repr(C)]
#[derive(Clone, Copy)]
struct VaPictureH264 {
    picture_id: u32,
    frame_idx: u32,
    flags: u32,
    top_field_order_cnt: i32,
    bottom_field_order_cnt: i32,
    va_reserved: [u32; VA_PADDING_LOW],
}

impl Default for VaPictureH264 {
    fn default() -> Self {
        Self {
            picture_id: VA_INVALID_ID,
            frame_idx: 0,
            flags: VA_PICTURE_H264_INVALID,
            top_field_order_cnt: 0,
            bottom_field_order_cnt: 0,
            va_reserved: [0; VA_PADDING_LOW],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VaPictureParameterBufferH264 {
    curr_pic: VaPictureH264,
    reference_frames: [VaPictureH264; 16],
    picture_width_in_mbs_minus1: u16,
    picture_height_in_mbs_minus1: u16,
    bit_depth_luma_minus8: u8,
    bit_depth_chroma_minus8: u8,
    num_ref_frames: u8,
    seq_fields: u32,
    num_slice_groups_minus1: u8,
    slice_group_map_type: u8,
    slice_group_change_rate_minus1: u16,
    pic_init_qp_minus26: i8,
    pic_init_qs_minus26: i8,
    chroma_qp_index_offset: i8,
    second_chroma_qp_index_offset: i8,
    pic_fields: u32,
    frame_num: u16,
    va_reserved: [u32; VA_PADDING_MEDIUM],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VaIqMatrixBufferH264 {
    scaling_list_4x4: [[u8; 16]; 6],
    scaling_list_8x8: [[u8; 64]; 2],
    va_reserved: [u32; VA_PADDING_LOW],
}

impl Default for VaIqMatrixBufferH264 {
    fn default() -> Self {
        Self {
            scaling_list_4x4: [[16; 16]; 6],
            scaling_list_8x8: [[16; 64]; 2],
            va_reserved: [0; VA_PADDING_LOW],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VaSliceParameterBufferH264 {
    slice_data_size: u32,
    slice_data_offset: u32,
    slice_data_flag: u32,
    slice_data_bit_offset: u16,
    first_mb_in_slice: u16,
    slice_type: u8,
    direct_spatial_mv_pred_flag: u8,
    num_ref_idx_l0_active_minus1: u8,
    num_ref_idx_l1_active_minus1: u8,
    cabac_init_idc: u8,
    slice_qp_delta: i8,
    disable_deblocking_filter_idc: u8,
    slice_alpha_c0_offset_div2: i8,
    slice_beta_offset_div2: i8,
    ref_pic_list0: [VaPictureH264; 32],
    ref_pic_list1: [VaPictureH264; 32],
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
    va_reserved: [u32; VA_PADDING_LOW],
}

impl Default for VaSliceParameterBufferH264 {
    fn default() -> Self {
        Self {
            slice_data_size: 0,
            slice_data_offset: 0,
            slice_data_flag: 0,
            slice_data_bit_offset: 0,
            first_mb_in_slice: 0,
            slice_type: 0,
            direct_spatial_mv_pred_flag: 0,
            num_ref_idx_l0_active_minus1: 0,
            num_ref_idx_l1_active_minus1: 0,
            cabac_init_idc: 0,
            slice_qp_delta: 0,
            disable_deblocking_filter_idc: 0,
            slice_alpha_c0_offset_div2: 0,
            slice_beta_offset_div2: 0,
            ref_pic_list0: [VaPictureH264::default(); 32],
            ref_pic_list1: [VaPictureH264::default(); 32],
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
            va_reserved: [0; VA_PADDING_LOW],
        }
    }
}

fn struct_as_bytes<T>(value: &T) -> &[u8] {
    // SAFETY: Caller passes `#[repr(C)]` POD VA-API parameter structs.
    unsafe { std::slice::from_raw_parts(std::ptr::from_ref(value).cast::<u8>(), size_of::<T>()) }
}

struct GpuPipeline {
    // Dropped explicitly in `Drop` in reverse dependency order before freeing `display`.
    context: std::mem::ManuallyDrop<VaApiContext<'static>>,
    surfaces: std::mem::ManuallyDrop<VaApiSurfaces<'static>>,
    config: std::mem::ManuallyDrop<VaApiConfig<'static>>,
    display: *mut VaApiDisplay,
    width: u32,
    height: u32,
}

// SAFETY: `GpuPipeline` owns the `VaApiDisplay` pointer exclusively and only exposes it
// through `&self`/`&mut self` on `VaApiH264Decoder`, never sharing across threads.
unsafe impl Send for GpuPipeline {}

impl GpuPipeline {
    fn create(coded_w: u32, coded_h: u32, profile: i32) -> Result<Self> {
        let dpy_ptr = Box::into_raw(Box::new(VaApiDisplay::open_default()?));
        // SAFETY: `dpy_ptr` stays valid until after `context`, `surfaces`, and `config` drop in `Drop`.
        let display: &'static VaApiDisplay = unsafe { &*dpy_ptr };
        let config = display
            .create_config(profile, VA_ENTRYPOINT_VLD)
            .or_else(|_| display.create_config(VA_PROFILE_H264_HIGH, VA_ENTRYPOINT_VLD))?;
        let surfaces = display.create_surfaces(coded_w, coded_h, SURFACE_POOL_SIZE)?;
        let context = VaApiContext::new(display, &config, coded_w, coded_h, &surfaces)?;
        Ok(Self {
            context: std::mem::ManuallyDrop::new(context),
            surfaces: std::mem::ManuallyDrop::new(surfaces),
            config: std::mem::ManuallyDrop::new(config),
            display: dpy_ptr,
            width: coded_w,
            height: coded_h,
        })
    }
}

impl Drop for GpuPipeline {
    fn drop(&mut self) {
        // SAFETY: Reverse creation order guarantees `display` outlives context, surfaces, and config.
        unsafe {
            std::mem::ManuallyDrop::drop(&mut self.context);
            std::mem::ManuallyDrop::drop(&mut self.surfaces);
            std::mem::ManuallyDrop::drop(&mut self.config);
            drop(Box::from_raw(self.display));
        }
    }
}

/// Registers the hardware-accelerated [`VaApiH264Decoder`],
/// [`crate::vaapi_hevc::VaApiHevcDecoder`], and
/// [`crate::vaapi_vp9::VaApiVp9Decoder`] into `registry`.
pub fn register_vaapi_decoders(registry: &mut crate::registry::CodecRegistry) {
    registry.register_decoder(
        crate::registry::CodecDescriptor {
            codec_id: CodecId::H264,
            implementation_name: "prism-vaapi-h264",
            capabilities: crate::registry::CodecCapabilities {
                decode: true,
                encode: false,
                hardware_accelerated: true,
            },
        },
        Box::new(|params| Ok(Box::new(VaApiH264Decoder::new(params)?))),
    );
    registry.register_decoder(
        crate::registry::CodecDescriptor {
            codec_id: CodecId::H265,
            implementation_name: "prism-vaapi-hevc",
            capabilities: crate::registry::CodecCapabilities {
                decode: true,
                encode: false,
                hardware_accelerated: true,
            },
        },
        Box::new(|params| Ok(Box::new(crate::vaapi_hevc::VaApiHevcDecoder::new(params)?))),
    );
    registry.register_decoder(
        crate::registry::CodecDescriptor {
            codec_id: CodecId::Vp9,
            implementation_name: "prism-vaapi-vp9",
            capabilities: crate::registry::CodecCapabilities {
                decode: true,
                encode: false,
                hardware_accelerated: true,
            },
        },
        Box::new(|params| Ok(Box::new(crate::vaapi_vp9::VaApiVp9Decoder::new(params)?))),
    );
}

pub(crate) fn crop_yuv420p(src: &VideoFrame, out_w: u32, out_h: u32) -> Result<VideoFrame> {
    let mut dst = VideoFrame::allocate(out_w, out_h, media_video::PixelFormat::Yuv420p, src.info)?;
    let y_w = out_w as usize;
    let y_h = out_h as usize;
    let uv_w = y_w.div_ceil(2);
    let uv_h = y_h.div_ceil(2);
    let specs = [(0usize, y_w, y_h), (1, uv_w, uv_h), (2, uv_w, uv_h)];
    for (idx, copy_w, copy_h) in specs {
        let Some(sp) = src.buffer.plane(idx) else {
            return Err(MediaError::InvalidData("missing source YUV plane".into()));
        };
        let Some(dp) = dst.buffer.planes_mut().get_mut(idx) else {
            return Err(MediaError::InvalidData("missing dest YUV plane".into()));
        };
        let s_stride = sp.stride();
        let d_stride = dp.stride();
        let s_data = sp.data();
        let d_data = dp.data_mut();
        for row in 0..copy_h {
            let s_off = row.saturating_mul(s_stride);
            let d_off = row.saturating_mul(d_stride);
            if s_off + copy_w <= s_data.len() && d_off + copy_w <= d_data.len() {
                d_data[d_off..d_off + copy_w].copy_from_slice(&s_data[s_off..s_off + copy_w]);
            }
        }
    }
    dst.color_space = src.color_space;
    dst.color_range = src.color_range;
    Ok(dst)
}

#[derive(Clone, Copy)]
struct RefSlot {
    surface_id: u32,
    frame_num: u32,
    poc: i32,
}

/// Hardware-accelerated Linux VA-API H.264/AVC [`Decoder`].
pub struct VaApiH264Decoder {
    avcc: Option<AvccConfig>,
    sps_map: HashMap<u32, SequenceParameterSet>,
    pps_map: HashMap<u32, PictureParameterSet>,
    pipeline: Option<GpuPipeline>,
    ref_slots: VecDeque<RefSlot>,
    next_surface_idx: usize,
    prev_poc_msb: i32,
    prev_poc_lsb: i32,
    reorder_buf: Vec<(i32, VideoFrame)>,
    pending: VecDeque<VideoFrame>,
    flushed: bool,
    time_base: TimeBase,
}

impl VaApiH264Decoder {
    /// Creates a new [`VaApiH264Decoder`] from container [`CodecParameters`].
    pub fn new(params: &CodecParameters) -> Result<Self> {
        if params.codec_id != CodecId::H264 {
            return Err(MediaError::UnsupportedCodec(params.codec_id.clone()));
        }
        // Verify a working VA-API DRM device exists upfront so CodecRegistry can fall back.
        let _ = VaApiDisplay::open_default()?;

        let mut sps_map = HashMap::new();
        let mut pps_map = HashMap::new();
        let avcc = if params.extra_data.is_empty() {
            None
        } else if let Ok(cfg) = AvccConfig::parse(&params.extra_data) {
            for sps_nal in &cfg.sps {
                if let Some(payload) = sps_nal.get(1..) {
                    let rbsp = remove_emulation_prevention_bytes(payload);
                    if let Ok(sps) = SequenceParameterSet::parse_rbsp(&rbsp) {
                        sps_map.insert(sps.id, sps);
                    }
                }
            }
            for pps_nal in &cfg.pps {
                if let Some(payload) = pps_nal.get(1..) {
                    let rbsp = remove_emulation_prevention_bytes(payload);
                    if let Ok(pps) = PictureParameterSet::parse_rbsp(&rbsp) {
                        pps_map.insert(pps.id, pps);
                    }
                }
            }
            Some(cfg)
        } else {
            None
        };

        let time_base = params
            .video
            .as_ref()
            .and_then(|v| v.frame_rate)
            .and_then(|r| TimeBase::new(r.den, r.num).ok())
            .unwrap_or_else(|| TimeBase::new(1, 90_000).unwrap_or(TimeBase::MPEG_TS));

        Ok(Self {
            avcc,
            sps_map,
            pps_map,
            pipeline: None,
            ref_slots: VecDeque::new(),
            next_surface_idx: 0,
            prev_poc_msb: 0,
            prev_poc_lsb: 0,
            reorder_buf: Vec::new(),
            pending: VecDeque::new(),
            flushed: false,
            time_base,
        })
    }

    fn ensure_pipeline(&mut self, sps: &SequenceParameterSet) -> Result<&GpuPipeline> {
        let coded_w = sps.coded_width();
        let coded_h = sps.coded_height();
        let needs_new = self
            .pipeline
            .as_ref()
            .is_none_or(|p| p.width != coded_w || p.height != coded_h);
        if needs_new {
            let profile = if sps.profile_idc >= 100 {
                VA_PROFILE_H264_HIGH
            } else {
                VA_PROFILE_H264_MAIN
            };
            self.pipeline = Some(GpuPipeline::create(coded_w, coded_h, profile)?);
            self.ref_slots.clear();
            self.next_surface_idx = 0;
        }
        self.pipeline
            .as_ref()
            .ok_or_else(|| MediaError::CodecError("VA-API pipeline missing".to_owned()))
    }

    #[allow(clippy::too_many_lines)]
    fn decode_slice_nal(
        &mut self,
        nal: &[u8],
        pts: Option<i64>,
        tb: TimeBase,
    ) -> Result<Option<VideoFrame>> {
        if nal.len() < 2 {
            return Ok(None);
        }
        let nal_header = nal[0];
        let nal_ref_idc = (nal_header >> 5) & 0x03;
        let unit_type = NalUnitType::from_raw(nal_header & 0x1F);
        match unit_type {
            NalUnitType::Sps => {
                let rbsp = remove_emulation_prevention_bytes(&nal[1..]);
                let sps = SequenceParameterSet::parse_rbsp(&rbsp)?;
                self.sps_map.insert(sps.id, sps);
                return Ok(None);
            }
            NalUnitType::Pps => {
                let rbsp = remove_emulation_prevention_bytes(&nal[1..]);
                let pps = PictureParameterSet::parse_rbsp(&rbsp)?;
                self.pps_map.insert(pps.id, pps);
                return Ok(None);
            }
            NalUnitType::SliceIdr | NalUnitType::SliceNonIdr => {}
            _ => return Ok(None),
        }

        let is_idr = unit_type == NalUnitType::SliceIdr;
        let rbsp = remove_emulation_prevention_bytes(&nal[1..]);
        let mut br = BitReader::new(&rbsp);
        let pps_probe = {
            let mut probe = BitReader::new(&rbsp);
            let _first_mb = probe.read_ue()?;
            let _st = probe.read_ue()?;
            probe.read_ue()?
        };
        let pps = self
            .pps_map
            .get(&pps_probe)
            .cloned()
            .ok_or_else(|| MediaError::InvalidData(format!("missing PPS {pps_probe}")))?;
        let sps = self
            .sps_map
            .get(&pps.sps_id)
            .cloned()
            .ok_or_else(|| MediaError::InvalidData(format!("missing SPS {}", pps.sps_id)))?;
        let hdr = SliceHeader::parse_full(&mut br, unit_type, nal_ref_idc, &sps, &pps)?;
        let slice_data_bit_offset = 8 + u16::try_from(br.bit_position()).unwrap_or(0);

        if is_idr {
            self.drain_reorder_buffer();
            self.ref_slots.clear();
            self.prev_poc_msb = 0;
            self.prev_poc_lsb = 0;
        }

        let poc = self.compute_poc(&sps, &hdr, is_idr, nal_ref_idc > 0);
        self.ensure_pipeline(&sps)?;
        let surface_idx = self.next_surface_idx % SURFACE_POOL_SIZE;
        self.next_surface_idx = self.next_surface_idx.wrapping_add(1);

        let refs_snapshot: Vec<RefSlot> = self.ref_slots.iter().copied().collect();
        let target_surface_id = {
            let pipe = self
                .pipeline
                .as_ref()
                .ok_or_else(|| MediaError::CodecError("VA-API pipeline missing".to_owned()))?;
            let sid = pipe.surfaces.ids()[surface_idx];

            let mut pic_param = build_pic_param(&sps, &pps, &hdr, sid, poc, nal_ref_idc > 0);
            for (idx, r) in refs_snapshot.iter().rev().take(16).enumerate() {
                pic_param.reference_frames[idx] = VaPictureH264 {
                    picture_id: r.surface_id,
                    frame_idx: r.frame_num,
                    flags: VA_PICTURE_H264_SHORT_TERM_REFERENCE,
                    top_field_order_cnt: r.poc,
                    bottom_field_order_cnt: r.poc,
                    va_reserved: [0; VA_PADDING_LOW],
                };
            }

            let iq = VaIqMatrixBufferH264::default();
            let mut slice_param = VaSliceParameterBufferH264 {
                slice_data_size: nal.len() as u32,
                slice_data_offset: 0,
                slice_data_flag: 0,
                slice_data_bit_offset,
                first_mb_in_slice: hdr.first_mb_in_slice as u16,
                slice_type: match hdr.slice_type {
                    SliceType::P => 0,
                    SliceType::B => 1,
                    SliceType::I => 2,
                    SliceType::Sp => 3,
                    SliceType::Si => 4,
                },
                direct_spatial_mv_pred_flag: u8::from(hdr.direct_spatial_mv_pred_flag),
                num_ref_idx_l0_active_minus1: hdr.num_ref_idx_l0_active_minus1 as u8,
                num_ref_idx_l1_active_minus1: hdr.num_ref_idx_l1_active_minus1 as u8,
                cabac_init_idc: hdr.cabac_init_idc,
                slice_qp_delta: hdr.slice_qp_delta as i8,
                disable_deblocking_filter_idc: hdr.disable_deblocking_filter_idc as u8,
                ..VaSliceParameterBufferH264::default()
            };
            populate_ref_pic_lists(&refs_snapshot, poc, hdr.slice_type, &mut slice_param);
            if let Some(ref pwt) = hdr.pred_weight_table {
                slice_param.luma_log2_weight_denom = pwt.luma_log2_weight_denom;
                slice_param.chroma_log2_weight_denom = pwt.chroma_log2_weight_denom;
                if !pwt.l0.is_empty() {
                    slice_param.luma_weight_l0_flag = 1;
                    slice_param.chroma_weight_l0_flag = 1;
                    for (i, rw) in pwt.l0.iter().take(32).enumerate() {
                        slice_param.luma_weight_l0[i] = rw.luma_weight as i16;
                        slice_param.luma_offset_l0[i] = rw.luma_offset as i16;
                        slice_param.chroma_weight_l0[i] =
                            [rw.chroma_weight[0] as i16, rw.chroma_weight[1] as i16];
                        slice_param.chroma_offset_l0[i] =
                            [rw.chroma_offset[0] as i16, rw.chroma_offset[1] as i16];
                    }
                }
                if !pwt.l1.is_empty() {
                    slice_param.luma_weight_l1_flag = 1;
                    slice_param.chroma_weight_l1_flag = 1;
                    for (i, rw) in pwt.l1.iter().take(32).enumerate() {
                        slice_param.luma_weight_l1[i] = rw.luma_weight as i16;
                        slice_param.luma_offset_l1[i] = rw.luma_offset as i16;
                        slice_param.chroma_weight_l1[i] =
                            [rw.chroma_weight[0] as i16, rw.chroma_weight[1] as i16];
                        slice_param.chroma_offset_l1[i] =
                            [rw.chroma_offset[0] as i16, rw.chroma_offset[1] as i16];
                    }
                }
            }

            let pic_buf = pipe.context.create_buffer(
                VA_BUFFER_PICTURE_PARAMETER,
                size_of::<VaPictureParameterBufferH264>(),
                1,
                struct_as_bytes(&pic_param),
            )?;
            let iq_buf = pipe.context.create_buffer(
                VA_BUFFER_IQ_MATRIX,
                size_of::<VaIqMatrixBufferH264>(),
                1,
                struct_as_bytes(&iq),
            )?;
            let sp_buf = pipe.context.create_buffer(
                VA_BUFFER_SLICE_PARAMETER,
                size_of::<VaSliceParameterBufferH264>(),
                1,
                struct_as_bytes(&slice_param),
            )?;
            let slice_data_buf =
                pipe.context
                    .create_buffer(VA_BUFFER_SLICE_DATA, nal.len(), 1, nal)?;

            pipe.context.begin_picture(sid)?;
            let mut ids = [
                pic_buf.raw_id(),
                iq_buf.raw_id(),
                sp_buf.raw_id(),
                slice_data_buf.raw_id(),
            ];
            pipe.context.render_buffers(&mut ids)?;
            pipe.context.end_picture()?;
            pipe.context.sync_surface(sid)?;

            let img = pipe.context.derive_image(sid)?;
            let mut vf = img.read_yuv420p(tb)?;
            let disp_w = sps.display_width();
            let disp_h = sps.display_height();
            if disp_w > 0 && disp_h > 0 && (vf.width > disp_w || vf.height > disp_h) {
                vf = crop_yuv420p(&vf, disp_w.min(vf.width), disp_h.min(vf.height))?;
            }
            vf.info.pts = pts;
            vf.info.is_keyframe = is_idr;
            (sid, vf)
        };

        if nal_ref_idc > 0 {
            self.ref_slots.push_back(RefSlot {
                surface_id: target_surface_id.0,
                frame_num: hdr.frame_num,
                poc,
            });
            let max_refs = sps.max_num_ref_frames.max(1) as usize;
            while self.ref_slots.len() > max_refs {
                let _ = self.ref_slots.pop_front();
            }
        }

        Ok(Some(target_surface_id.1))
    }

    #[allow(clippy::similar_names)]
    fn compute_poc(
        &mut self,
        sps: &SequenceParameterSet,
        hdr: &SliceHeader,
        is_idr: bool,
        is_ref: bool,
    ) -> i32 {
        if is_idr {
            return 0;
        }
        if sps.pic_order_cnt_type == 0 {
            let max_poc_lsb = 1_i32 << (sps.log2_max_pic_order_cnt_lsb_minus4 + 4);
            let poc_lsb = hdr.pic_order_cnt_lsb.unwrap_or(0) as i32;
            let poc_msb = if poc_lsb < self.prev_poc_lsb
                && (self.prev_poc_lsb - poc_lsb) >= (max_poc_lsb / 2)
            {
                self.prev_poc_msb + max_poc_lsb
            } else if poc_lsb > self.prev_poc_lsb
                && (poc_lsb - self.prev_poc_lsb) > (max_poc_lsb / 2)
            {
                self.prev_poc_msb - max_poc_lsb
            } else {
                self.prev_poc_msb
            };
            if is_ref {
                self.prev_poc_msb = poc_msb;
                self.prev_poc_lsb = poc_lsb;
            }
            poc_msb + poc_lsb
        } else {
            (hdr.frame_num as i32) * 2
        }
    }

    fn drain_reorder_buffer(&mut self) {
        self.reorder_buf.sort_by_key(|(poc, _)| *poc);
        for (_, frame) in self.reorder_buf.drain(..) {
            self.pending.push_back(frame);
        }
    }
}

fn populate_ref_pic_lists(
    refs: &[RefSlot],
    curr_poc: i32,
    slice_type: SliceType,
    slice_param: &mut VaSliceParameterBufferH264,
) {
    let to_va_pic = |r: &RefSlot| VaPictureH264 {
        picture_id: r.surface_id,
        frame_idx: r.frame_num,
        flags: VA_PICTURE_H264_SHORT_TERM_REFERENCE,
        top_field_order_cnt: r.poc,
        bottom_field_order_cnt: r.poc,
        va_reserved: [0; VA_PADDING_LOW],
    };

    if matches!(slice_type, SliceType::B) {
        let mut past: Vec<&RefSlot> = refs.iter().filter(|r| r.poc < curr_poc).collect();
        past.sort_by_key(|a| std::cmp::Reverse(a.poc));
        let mut future: Vec<&RefSlot> = refs.iter().filter(|r| r.poc >= curr_poc).collect();
        future.sort_by_key(|r| r.poc);

        for (l0_idx, r) in past.iter().chain(future.iter()).take(32).enumerate() {
            slice_param.ref_pic_list0[l0_idx] = to_va_pic(r);
        }
        for (l1_idx, r) in future.iter().chain(past.iter()).take(32).enumerate() {
            slice_param.ref_pic_list1[l1_idx] = to_va_pic(r);
        }
    } else {
        for (idx, r) in refs.iter().rev().take(32).enumerate() {
            slice_param.ref_pic_list0[idx] = to_va_pic(r);
        }
    }
}

fn build_pic_param(
    sps: &SequenceParameterSet,
    pps: &PictureParameterSet,
    hdr: &SliceHeader,
    surface_id: u32,
    poc: i32,
    is_ref: bool,
) -> VaPictureParameterBufferH264 {
    let seq_fields = (sps.chroma_format_idc & 0x03)
        | (u32::from(sps.gaps_in_frame_num_value_allowed_flag) << 3)
        | (u32::from(sps.frame_mbs_only_flag) << 4)
        | (u32::from(sps.mb_adaptive_frame_field_flag) << 5)
        | (u32::from(sps.direct_8x8_inference_flag) << 6)
        | ((sps.log2_max_frame_num_minus4 & 0x0F) << 8)
        | ((sps.pic_order_cnt_type & 0x03) << 12)
        | ((sps.log2_max_pic_order_cnt_lsb_minus4 & 0x0F) << 14);

    let pic_fields = u32::from(pps.cabac)
        | (u32::from(pps.weighted_pred_flag) << 1)
        | ((u32::from(pps.weighted_bipred_idc) & 0x03) << 2)
        | (u32::from(pps.transform_8x8_mode_flag) << 4)
        | (u32::from(pps.constrained_intra_pred_flag) << 6)
        | (u32::from(pps.pic_order_present_flag) << 7)
        | (u32::from(pps.deblocking_filter_control_present_flag) << 8)
        | (u32::from(pps.redundant_pic_cnt_present_flag) << 9)
        | (u32::from(is_ref) << 10);

    VaPictureParameterBufferH264 {
        curr_pic: VaPictureH264 {
            picture_id: surface_id,
            frame_idx: hdr.frame_num,
            flags: if is_ref {
                VA_PICTURE_H264_SHORT_TERM_REFERENCE
            } else {
                0
            },
            top_field_order_cnt: poc,
            bottom_field_order_cnt: poc,
            va_reserved: [0; VA_PADDING_LOW],
        },
        reference_frames: [VaPictureH264::default(); 16],
        picture_width_in_mbs_minus1: sps.pic_width_in_mbs_minus1 as u16,
        picture_height_in_mbs_minus1: sps.pic_height_in_map_units_minus1 as u16,
        bit_depth_luma_minus8: sps.bit_depth_luma.saturating_sub(8),
        bit_depth_chroma_minus8: sps.bit_depth_chroma.saturating_sub(8),
        num_ref_frames: sps.max_num_ref_frames as u8,
        seq_fields,
        num_slice_groups_minus1: pps.num_slice_groups_minus1 as u8,
        slice_group_map_type: 0,
        slice_group_change_rate_minus1: 0,
        pic_init_qp_minus26: pps.pic_init_qp_minus26 as i8,
        pic_init_qs_minus26: pps.pic_init_qs_minus26 as i8,
        chroma_qp_index_offset: pps.chroma_qp_index_offset as i8,
        second_chroma_qp_index_offset: pps.second_chroma_qp_index_offset as i8,
        pic_fields,
        frame_num: hdr.frame_num as u16,
        va_reserved: [0; VA_PADDING_MEDIUM],
    }
}

impl Decoder for VaApiH264Decoder {
    fn codec_id(&self) -> CodecId {
        CodecId::H264
    }

    fn send_packet(&mut self, packet: &Packet) -> Result<()> {
        if self.flushed {
            return Err(MediaError::EndOfStream);
        }
        let nals = if let Some(ref avcc) = self.avcc {
            split_avcc_nalus(&packet.data, avcc.nal_length_size)?
        } else {
            split_annex_b_nalus(&packet.data)
        };
        let tb = if packet.time_base.num() > 0 && packet.time_base.den() > 0 {
            packet.time_base
        } else {
            self.time_base
        };
        for nal in nals {
            if let Some(vf) = self.decode_slice_nal(nal, packet.pts, tb)? {
                let poc = if let Some(last) = self.ref_slots.back()
                    && vf.info.is_keyframe
                {
                    last.poc
                } else {
                    self.prev_poc_msb + self.prev_poc_lsb
                };
                self.reorder_buf.push((poc, vf));
                if self.reorder_buf.len() > REORDER_DEPTH {
                    if let Some((min_idx, _)) = self
                        .reorder_buf
                        .iter()
                        .enumerate()
                        .min_by_key(|(_, (p, _))| *p)
                    {
                        let (_, frame) = self.reorder_buf.remove(min_idx);
                        self.pending.push_back(frame);
                    }
                }
            }
        }
        Ok(())
    }

    fn receive_frame(&mut self) -> Result<DecodedFrame> {
        if let Some(vf) = self.pending.pop_front() {
            return Ok(DecodedFrame::Video(vf));
        }
        if self.flushed {
            Err(MediaError::EndOfStream)
        } else {
            Err(MediaError::NeedMoreData)
        }
    }

    fn flush(&mut self) -> Result<()> {
        self.drain_reorder_buffer();
        self.flushed = true;
        Ok(())
    }

    fn reset(&mut self) {
        self.ref_slots.clear();
        self.reorder_buf.clear();
        self.prev_poc_msb = 0;
        self.prev_poc_lsb = 0;
        self.pending.clear();
        self.flushed = false;
    }
}

#[cfg(test)]
mod tests {
    use media_core::FrameInfo;
    use media_video::PixelFormat;

    use super::*;
    use crate::encoder::Encoder;
    use crate::h264::{H264Decoder, H264Encoder, H264EncoderConfig};

    #[test]
    fn vaapi_h264_decoder_matches_software_decoder_on_live_gpu() {
        if VaApiDisplay::open_default().is_err() {
            return;
        }
        let mut enc = H264Encoder::new(H264EncoderConfig {
            width: 64,
            height: 64,
            qp: 26,
            keyframe_interval: 10,
        })
        .expect("enc");
        let params = enc.codec_parameters(30, 1);

        let tb = TimeBase::new(1, 30).expect("tb");
        let mut vf =
            VideoFrame::allocate(64, 64, PixelFormat::Yuv420p, FrameInfo::new(tb)).expect("vf");
        vf.buffer.planes_mut()[0].data_mut().fill(140);
        vf.buffer.planes_mut()[1].data_mut().fill(128);
        vf.buffer.planes_mut()[2].data_mut().fill(128);

        enc.send_frame(&DecodedFrame::Video(vf)).expect("send");
        enc.flush().expect("flush");
        let pkt = enc.receive_packet().expect("pkt");

        let mut sw = H264Decoder::new(&params).expect("sw dec");
        sw.send_packet(&pkt).expect("sw send");
        let DecodedFrame::Video(sw_frame) = sw.receive_frame().expect("sw frame") else {
            panic!("expected video");
        };

        let mut hw = VaApiH264Decoder::new(&params).expect("hw dec");
        hw.send_packet(&pkt).expect("hw send");
        hw.flush().expect("hw flush");
        let DecodedFrame::Video(hw_frame) = hw.receive_frame().expect("hw frame") else {
            panic!("expected video");
        };

        assert_eq!(hw_frame.width, 64);
        assert_eq!(hw_frame.height, 64);
        let sw_y = sw_frame.buffer.plane(0).expect("sw y").data()[0];
        let hw_y = hw_frame.buffer.plane(0).expect("hw y").data()[0];
        assert!(
            sw_y.abs_diff(hw_y) <= 2,
            "GPU decode luma mismatch: sw={sw_y} hw={hw_y}"
        );
    }
}
