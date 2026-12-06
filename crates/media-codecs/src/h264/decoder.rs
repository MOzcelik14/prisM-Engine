//! H.264/AVC [`Decoder`] implementation and built-in registry helper.

use std::collections::{HashMap, VecDeque};

use media_core::{CodecId, CodecParameters, FrameInfo, MediaError, Packet, Result};
use media_io::BitReader;
use media_video::{FramePool, PixelFormat, Plane, VideoFrame, VideoFramePool};

use crate::decoder::{DecodedFrame, Decoder};
use crate::h264::cabac::CabacDecoder;
use crate::h264::cabac_mb::{
    BSliceInfo, CabacMbState, PSliceInfo, decode_cabac_b_slice, decode_cabac_i_slice_with_state,
    decode_cabac_p_slice,
};
use crate::h264::deblock::deblock_frame;
use crate::h264::dpb::DecodedPictureBuffer;
use crate::h264::macroblock::{MacroblockContext, decode_cavlc_i_macroblock, decode_cavlc_p_slice};
use crate::h264::nal::{
    AvccConfig, NalUnitHeader, NalUnitType, remove_emulation_prevention_bytes, split_annex_b_nalus,
    split_avcc_nalus,
};
use crate::h264::pps::PictureParameterSet;
use crate::h264::scaling::resolve_scaling_lists;
use crate::h264::slice::{SliceHeader, SliceType};
use crate::h264::sps::SequenceParameterSet;
use crate::registry::{CodecCapabilities, CodecDescriptor, CodecRegistry};

/// Registers built-in native decoders (`prism-h264`, `prism-aac`, `prism-pcm`) into `registry`.
pub fn register_builtin_decoders(registry: &mut CodecRegistry) {
    registry.register_decoder(
        CodecDescriptor {
            codec_id: CodecId::H264,
            implementation_name: "prism-h264",
            capabilities: CodecCapabilities {
                decode: true,
                encode: false,
                hardware_accelerated: false,
            },
        },
        Box::new(|params| Ok(Box::new(H264Decoder::new(params)?))),
    );
    registry.register_decoder(
        CodecDescriptor {
            codec_id: CodecId::Av1,
            implementation_name: "prism-rav1d-av1",
            capabilities: CodecCapabilities {
                decode: true,
                encode: false,
                hardware_accelerated: false,
            },
        },
        Box::new(|params| Ok(Box::new(crate::av1::Av1Decoder::new(params)?))),
    );
    register_builtin_audio_decoders(registry);
}

fn register_builtin_audio_decoders(registry: &mut CodecRegistry) {
    registry.register_decoder(
        CodecDescriptor {
            codec_id: CodecId::Aac,
            implementation_name: "prism-aac",
            capabilities: CodecCapabilities {
                decode: true,
                encode: false,
                hardware_accelerated: false,
            },
        },
        Box::new(|params| Ok(Box::new(crate::aac::AacDecoder::new(params)?))),
    );
    registry.register_decoder(
        CodecDescriptor {
            codec_id: CodecId::Pcm,
            implementation_name: "prism-pcm",
            capabilities: CodecCapabilities {
                decode: true,
                encode: false,
                hardware_accelerated: false,
            },
        },
        Box::new(|params| Ok(Box::new(crate::pcm::PcmDecoder::new(params)?))),
    );
    registry.register_decoder(
        CodecDescriptor {
            codec_id: CodecId::Flac,
            implementation_name: "prism-flac",
            capabilities: CodecCapabilities {
                decode: true,
                encode: false,
                hardware_accelerated: false,
            },
        },
        Box::new(|params| Ok(Box::new(crate::flac::FlacDecoder::new(params)?))),
    );
    registry.register_decoder(
        CodecDescriptor {
            codec_id: CodecId::Mp3,
            implementation_name: "prism-symphonia-mp3",
            capabilities: CodecCapabilities {
                decode: true,
                encode: false,
                hardware_accelerated: false,
            },
        },
        Box::new(|params| Ok(Box::new(crate::mp3::Mp3Decoder::new(params)?))),
    );
    registry.register_decoder(
        CodecDescriptor {
            codec_id: CodecId::Vorbis,
            implementation_name: "prism-symphonia-vorbis",
            capabilities: CodecCapabilities {
                decode: true,
                encode: false,
                hardware_accelerated: false,
            },
        },
        Box::new(|params| Ok(Box::new(crate::vorbis_alac::VorbisDecoder::new(params)?))),
    );
    registry.register_decoder(
        CodecDescriptor {
            codec_id: CodecId::Alac,
            implementation_name: "prism-symphonia-alac",
            capabilities: CodecCapabilities {
                decode: true,
                encode: false,
                hardware_accelerated: false,
            },
        },
        Box::new(|params| Ok(Box::new(crate::vorbis_alac::AlacDecoder::new(params)?))),
    );
    registry.register_decoder(
        CodecDescriptor {
            codec_id: CodecId::Opus,
            implementation_name: "prism-symphonia-opus",
            capabilities: CodecCapabilities {
                decode: true,
                encode: false,
                hardware_accelerated: false,
            },
        },
        Box::new(|params| Ok(Box::new(crate::opus::OpusDecoder::new(params)?))),
    );
}

/// Native Rust H.264/AVC 8-bit 4:2:0 decoder.
pub struct H264Decoder {
    sps: HashMap<u32, SequenceParameterSet>,
    pps: HashMap<u32, PictureParameterSet>,
    nal_length_size: Option<u8>,
    dpb: DecodedPictureBuffer,
    pending_frames: VecDeque<VideoFrame>,
    reorder_buf: Vec<(i32, VideoFrame)>,
    prev_poc_msb: i32,
    prev_poc_lsb: u32,
    flushed: bool,
    frame_pool: VideoFramePool,
    cabac_state: CabacMbState,
    mb_ctx: MacroblockContext,
}

impl H264Decoder {
    /// Creates a new `H264Decoder` from [`CodecParameters`], parsing `avcC` `extra_data`
    /// if provided.
    pub fn new(params: &CodecParameters) -> Result<Self> {
        if params.codec_id != CodecId::H264 {
            return Err(MediaError::UnsupportedCodec(params.codec_id.clone()));
        }

        let mut decoder = Self {
            sps: HashMap::new(),
            pps: HashMap::new(),
            nal_length_size: None,
            dpb: DecodedPictureBuffer::new(4),
            pending_frames: VecDeque::new(),
            reorder_buf: Vec::new(),
            prev_poc_msb: 0,
            prev_poc_lsb: 0,
            flushed: false,
            frame_pool: VideoFramePool::new(8, 64 * 1024 * 1024),
            cabac_state: CabacMbState::default(),
            mb_ctx: MacroblockContext::default(),
        };

        if !params.extra_data.is_empty() {
            let avcc = AvccConfig::parse(&params.extra_data)?;
            decoder.nal_length_size = Some(avcc.nal_length_size);
            for raw_sps in &avcc.sps {
                decoder.ingest_nal(raw_sps)?;
            }
            for raw_pps in &avcc.pps {
                decoder.ingest_nal(raw_pps)?;
            }
        }

        Ok(decoder)
    }

    fn ingest_nal(&mut self, nal: &[u8]) -> Result<()> {
        if nal.is_empty() {
            return Ok(());
        }
        let hdr = NalUnitHeader::parse(nal[0])?;
        let payload = &nal[1..];
        match hdr.unit_type {
            NalUnitType::Sps => {
                let sps = SequenceParameterSet::parse_rbsp(payload)?;
                self.dpb.set_max_ref_frames(sps.max_num_ref_frames as usize);
                self.sps.insert(sps.id, sps);
            }
            NalUnitType::Pps => {
                let pps = PictureParameterSet::parse_rbsp(payload)?;
                self.pps.insert(pps.id, pps);
            }
            _ => {}
        }
        Ok(())
    }

    fn drain_reorder_buf(&mut self) {
        if self.reorder_buf.is_empty() {
            return;
        }
        self.reorder_buf.sort_by_key(|(poc, _)| *poc);
        for (_, frame) in self.reorder_buf.drain(..) {
            self.pending_frames.push_back(frame);
        }
    }

    fn compute_poc(
        &mut self,
        poc_type: u32,
        log2_max_poc_lsb_minus4: u32,
        slice: &SliceHeader,
        is_ref: bool,
    ) -> i32 {
        if poc_type != 0 {
            return i32::try_from(slice.frame_num)
                .unwrap_or(i32::MAX / 2)
                .saturating_mul(2);
        }
        let max_poc_lsb = 1_i64 << ((log2_max_poc_lsb_minus4 + 4).min(30));
        let raw_lsb = slice.pic_order_cnt_lsb.unwrap_or(0);
        let cur_low = i64::from(raw_lsb);
        let prev_low = i64::from(self.prev_poc_lsb);
        let prev_high = i64::from(self.prev_poc_msb);
        let cur_high = if cur_low < prev_low && (prev_low - cur_low) >= (max_poc_lsb / 2) {
            prev_high + max_poc_lsb
        } else if cur_low > prev_low && (cur_low - prev_low) > (max_poc_lsb / 2) {
            prev_high - max_poc_lsb
        } else {
            prev_high
        };
        let cur_poc = i32::try_from(cur_high + cur_low).unwrap_or(0);
        if is_ref {
            self.prev_poc_msb = i32::try_from(cur_high).unwrap_or(0);
            self.prev_poc_lsb = raw_lsb;
        }
        cur_poc
    }

    fn enqueue_decoded_frame(
        &mut self,
        cur_poc: i32,
        poc_type: u32,
        max_ref_frames: u32,
        frame: VideoFrame,
    ) {
        if poc_type == 0 {
            self.reorder_buf.push((cur_poc, frame));
            self.reorder_buf.sort_by_key(|(poc, _)| *poc);
            let reorder_cap = (max_ref_frames as usize).clamp(4, 16);
            while self.reorder_buf.len() > reorder_cap {
                let (_, oldest) = self.reorder_buf.remove(0);
                self.pending_frames.push_back(oldest);
            }
        } else {
            self.drain_reorder_buf();
            self.pending_frames.push_back(frame);
        }
    }

    #[allow(clippy::too_many_lines)]
    fn decode_slice(
        &mut self,
        nal_payload: &[u8],
        hdr: NalUnitHeader,
        packet: &Packet,
    ) -> Result<()> {
        if hdr.unit_type == NalUnitType::SliceIdr {
            self.drain_reorder_buf();
            for evicted in self.dpb.drain_frames() {
                self.frame_pool.release(evicted);
            }
            self.prev_poc_msb = 0;
            self.prev_poc_lsb = 0;
        }

        let rbsp = remove_emulation_prevention_bytes(nal_payload);
        let mut br = BitReader::new(&rbsp);

        let pps_id = {
            let mut peek = BitReader::new(&rbsp);
            let _first_mb = peek.read_ue()?;
            let _slice_type = peek.read_ue()?;
            peek.read_ue()?
        };
        let pps = self.pps.get(&pps_id).ok_or_else(|| {
            MediaError::InvalidData(format!("missing active PPS {pps_id} for H.264 slice"))
        })?;
        let sps = self.sps.get(&pps.sps_id).ok_or_else(|| {
            MediaError::InvalidData(format!("missing SPS {} referenced by PPS", pps.sps_id))
        })?;

        let slice = SliceHeader::parse_full(&mut br, hdr.unit_type, hdr.nal_ref_idc, sps, pps)?;
        if !matches!(slice.slice_type, SliceType::I | SliceType::P | SliceType::B) {
            return Err(MediaError::UnsupportedFormat(format!(
                "H.264 slice type {:?} decoding is not yet implemented",
                slice.slice_type
            )));
        }

        let width = sps.display_width();
        let height = sps.display_height();
        if width == 0 || height == 0 || sps.chroma_format_idc != 1 || sps.bit_depth_luma != 8 {
            return Err(MediaError::UnsupportedFormat(
                "only 8-bit 4:2:0 H.264 frames are supported".to_owned(),
            ));
        }

        let mb_w = (sps.pic_width_in_mbs_minus1 + 1) as usize;
        let mb_h = (sps.pic_height_in_map_units_minus1 + 1) as usize;
        let total_mbs = mb_w * mb_h;

        let mut frame = self.frame_pool.acquire(
            sps.coded_width(),
            sps.coded_height(),
            PixelFormat::Yuv420p,
            FrameInfo {
                pts: packet.pts,
                dts: packet.dts,
                duration: packet.duration,
                time_base: packet.time_base,
                is_keyframe: hdr.unit_type == NalUnitType::SliceIdr,
            },
        )?;

        let slice_qp = 26 + pps.pic_init_qp_minus26 + slice.slice_qp_delta;
        let poc_type = sps.pic_order_cnt_type;
        let log2_poc_lsb = sps.log2_max_pic_order_cnt_lsb_minus4;
        let log2_frame_num = sps.log2_max_frame_num_minus4;
        let max_ref_frames = sps.max_num_ref_frames;
        let direct_8x8_inference_flag = sps.direct_8x8_inference_flag;
        let cabac = pps.cabac;
        let weighted_bipred_idc = pps.weighted_bipred_idc;
        let transform_8x8_mode_flag = pps.transform_8x8_mode_flag;
        let chroma_qp_index_offset = pps.chroma_qp_index_offset;
        let second_chroma_qp_index_offset = pps.second_chroma_qp_index_offset;
        let scaling_lists = resolve_scaling_lists(&sps.scaling_matrices, &pps.scaling_matrices);
        let crop = sps.crop;
        let crop_frame_unit = if sps.frame_mbs_only_flag {
            1_u32
        } else {
            2_u32
        };

        let cur_poc = self.compute_poc(poc_type, log2_poc_lsb, &slice, hdr.nal_ref_idc != 0);
        let cfg = SliceDecodeCfg {
            cur_poc,
            max_frame_num: 1_u32 << ((log2_frame_num + 4).min(30)),
            total_mbs,
            direct_8x8_inference_flag,
            cabac,
            weighted_bipred_idc,
            transform_8x8_mode_flag,
        };

        let mut mb_ctx = std::mem::take(&mut self.mb_ctx);
        mb_ctx.prepare(mb_w, mb_h, slice_qp);
        mb_ctx.chroma_qp_index_offset = chroma_qp_index_offset;
        mb_ctx.second_chroma_qp_index_offset = second_chroma_qp_index_offset;
        mb_ctx.scaling_lists = scaling_lists;
        let decode_res = self.decode_slice_body(&mut br, &slice, &cfg, &mut frame, &mut mb_ctx);
        if decode_res.is_err() {
            self.frame_pool.release(frame);
            self.mb_ctx = mb_ctx;
            return decode_res;
        }
        if slice.disable_deblocking_filter_idc != 1 {
            deblock_frame(&mut frame, mb_w, mb_h, &mb_ctx.mb_qps, &mb_ctx.mb_is_intra);
        }

        if hdr.nal_ref_idc != 0 {
            let has_mmco_reset = slice
                .mmco_ops
                .iter()
                .any(|op| matches!(op, crate::h264::slice::MmcoOp::ResetAll));
            for ev in self
                .dpb
                .apply_mmco(&slice.mmco_ops, slice.frame_num, cfg.max_frame_num)
            {
                self.frame_pool.release(ev);
            }
            if has_mmco_reset {
                self.prev_poc_msb = 0;
                self.prev_poc_lsb = 0;
            }
            if let Some(evicted) = self.dpb.push_reference_with_col_evict(
                frame.clone(),
                slice.frame_num,
                cur_poc,
                mb_ctx.compute_col_zero(),
            ) {
                self.frame_pool.release(evicted);
            }
        }
        self.mb_ctx = mb_ctx;

        let out_frame = crop_yuv420p_frame(frame, crop, crop_frame_unit, width, height)?;
        self.enqueue_decoded_frame(cur_poc, poc_type, max_ref_frames, out_frame);
        Ok(())
    }

    fn decode_slice_body(
        &mut self,
        br: &mut BitReader<'_>,
        slice: &SliceHeader,
        cfg: &SliceDecodeCfg,
        frame: &mut VideoFrame,
        mb_ctx: &mut MacroblockContext,
    ) -> Result<()> {
        if matches!(slice.slice_type, SliceType::P | SliceType::B) && self.dpb.is_empty() {
            return Err(MediaError::InvalidData(format!(
                "{:?}-slice requires a reference frame in DPB",
                slice.slice_type
            )));
        }

        let total_mbs = cfg.total_mbs;
        if cfg.cabac {
            br.align_to_byte();
            let remaining = br.read_aligned_bytes(br.bytes_remaining())?;
            let mut cabac = CabacDecoder::new(remaining)?;
            match slice.slice_type {
                SliceType::I => decode_cabac_i_slice_with_state(
                    &mut cabac,
                    frame,
                    mb_ctx,
                    total_mbs,
                    cfg.transform_8x8_mode_flag,
                    &mut self.cabac_state,
                ),
                SliceType::P => {
                    let (ref_l0, _) =
                        self.dpb
                            .build_ref_lists(slice, cfg.cur_poc, cfg.max_frame_num);
                    let info = PSliceInfo {
                        ref_l0: &ref_l0,
                        num_ref_idx_l0_active_minus1: slice.num_ref_idx_l0_active_minus1,
                        cabac_init_idc: slice.cabac_init_idc,
                        transform_8x8_mode_flag: cfg.transform_8x8_mode_flag,
                        pred_weight_table: slice.pred_weight_table.as_ref(),
                    };
                    decode_cabac_p_slice(
                        &mut cabac,
                        frame,
                        &info,
                        mb_ctx,
                        total_mbs,
                        &mut self.cabac_state,
                    )
                }
                SliceType::B => {
                    let (ref_l0, ref_l1) =
                        self.dpb
                            .build_ref_lists(slice, cfg.cur_poc, cfg.max_frame_num);
                    let info = BSliceInfo {
                        ref_l0: &ref_l0,
                        ref_l1: &ref_l1,
                        num_ref_idx_l0_active_minus1: slice.num_ref_idx_l0_active_minus1,
                        num_ref_idx_l1_active_minus1: slice.num_ref_idx_l1_active_minus1,
                        cabac_init_idc: slice.cabac_init_idc,
                        cur_poc: cfg.cur_poc,
                        weighted_bipred_idc: cfg.weighted_bipred_idc,
                        direct_spatial_mv_pred_flag: slice.direct_spatial_mv_pred_flag,
                        direct_8x8_inference_flag: cfg.direct_8x8_inference_flag,
                        transform_8x8_mode_flag: cfg.transform_8x8_mode_flag,
                        pred_weight_table: slice.pred_weight_table.as_ref(),
                    };
                    decode_cabac_b_slice(
                        &mut cabac,
                        frame,
                        &info,
                        mb_ctx,
                        total_mbs,
                        &mut self.cabac_state,
                    )
                }
                _ => unreachable!(),
            }
        } else {
            match slice.slice_type {
                SliceType::I => {
                    for mb_idx in 0..total_mbs {
                        decode_cavlc_i_macroblock(br, frame, mb_ctx, mb_idx)?;
                    }
                    Ok(())
                }
                SliceType::P => decode_cavlc_p_slice(
                    br,
                    frame,
                    &self.dpb,
                    slice.num_ref_idx_l0_active_minus1,
                    mb_ctx,
                    total_mbs,
                ),
                SliceType::B => Err(MediaError::UnsupportedFormat(
                    "H.264 CAVLC B-slice decoding is not implemented".to_owned(),
                )),
                _ => unreachable!(),
            }
        }
    }
}

struct SliceDecodeCfg {
    cur_poc: i32,
    max_frame_num: u32,
    total_mbs: usize,
    direct_8x8_inference_flag: bool,
    cabac: bool,
    weighted_bipred_idc: u8,
    transform_8x8_mode_flag: bool,
}

impl Decoder for H264Decoder {
    fn codec_id(&self) -> CodecId {
        CodecId::H264
    }

    fn send_packet(&mut self, packet: &Packet) -> Result<()> {
        self.flushed = false;
        let nalus: Vec<&[u8]> = if let Some(len_size) = self.nal_length_size {
            split_avcc_nalus(&packet.data, len_size)?
        } else {
            split_annex_b_nalus(&packet.data)
        };

        for nal in nalus {
            if nal.is_empty() {
                continue;
            }
            let hdr = NalUnitHeader::parse(nal[0])?;
            match hdr.unit_type {
                NalUnitType::Sps | NalUnitType::Pps => self.ingest_nal(nal)?,
                NalUnitType::SliceIdr | NalUnitType::SliceNonIdr => {
                    self.decode_slice(&nal[1..], hdr, packet)?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn receive_frame(&mut self) -> Result<DecodedFrame> {
        if let Some(frame) = self.pending_frames.pop_front() {
            return Ok(DecodedFrame::Video(frame));
        }
        if self.flushed {
            Err(MediaError::EndOfStream)
        } else {
            Err(MediaError::NeedMoreData)
        }
    }

    fn flush(&mut self) -> Result<()> {
        self.drain_reorder_buf();
        self.flushed = true;
        Ok(())
    }

    fn reset(&mut self) {
        self.pending_frames.clear();
        self.reorder_buf.clear();
        for frame in self.dpb.drain_frames() {
            self.frame_pool.release(frame);
        }
        self.prev_poc_msb = 0;
        self.prev_poc_lsb = 0;
        self.flushed = false;
    }
}

fn crop_yuv420p_frame(
    mut frame: VideoFrame,
    crop: (u32, u32, u32, u32),
    frame_unit: u32,
    out_w: u32,
    out_h: u32,
) -> Result<VideoFrame> {
    if crop == (0, 0, 0, 0) && frame.width == out_w && frame.height == out_h {
        return Ok(frame);
    }

    // Fast zero-copy crop when only bottom rows are trimmed (e.g., 1920x1088 -> 1920x1080).
    if crop.0 == 0 && crop.2 == 0 && out_w == frame.width && out_h <= frame.height {
        let h_y = usize::try_from(out_h).unwrap_or(0);
        let h_c = h_y.div_ceil(2);
        let planes = frame.buffer.planes_mut();
        planes[0].crop_height(h_y);
        planes[1].crop_height(h_c);
        planes[2].crop_height(h_c);
        frame.height = out_h;
        return Ok(frame);
    }

    let mut out = VideoFrame::allocate(out_w, out_h, PixelFormat::Yuv420p, frame.info)?;
    let left_c = usize::try_from(crop.0).unwrap_or(usize::MAX);
    let top_c = usize::try_from(crop.2.saturating_mul(frame_unit)).unwrap_or(usize::MAX);
    let left_y = left_c.saturating_mul(2);
    let top_y = top_c.saturating_mul(2);
    let w_y = usize::try_from(out_w).unwrap_or(0);
    let h_y = usize::try_from(out_h).unwrap_or(0);
    let w_c = w_y.div_ceil(2);
    let h_c = h_y.div_ceil(2);

    let src_planes = frame.buffer.planes();
    let dst_planes = out.buffer.planes_mut();
    copy_cropped_plane(&src_planes[0], &mut dst_planes[0], left_y, top_y, w_y, h_y)?;
    copy_cropped_plane(&src_planes[1], &mut dst_planes[1], left_c, top_c, w_c, h_c)?;
    copy_cropped_plane(&src_planes[2], &mut dst_planes[2], left_c, top_c, w_c, h_c)?;
    Ok(out)
}

fn copy_cropped_plane(
    src: &Plane,
    dst: &mut Plane,
    left: usize,
    top: usize,
    copy_w: usize,
    copy_h: usize,
) -> Result<()> {
    let src_stride = src.stride();
    let dst_stride = dst.stride();
    let src_data = src.data();
    let dst_data = dst.data_mut();
    let need_cols = left
        .checked_add(copy_w)
        .ok_or_else(|| MediaError::InvalidData("crop column offset overflow".to_owned()))?;
    if need_cols > src_stride || top.checked_add(copy_h).is_none() {
        return Err(MediaError::InvalidData(
            "H.264 frame crop rectangle exceeds coded plane bounds".to_owned(),
        ));
    }
    if copy_h > 0 && (top + copy_h - 1) * src_stride + need_cols > src_data.len() {
        return Err(MediaError::InvalidData(
            "H.264 frame crop rectangle exceeds coded plane buffer".to_owned(),
        ));
    }

    for r in 0..copy_h {
        let src_off = (top + r) * src_stride + left;
        let dst_off = r * dst_stride;
        dst_data[dst_off..dst_off + copy_w].copy_from_slice(&src_data[src_off..src_off + copy_w]);
    }
    Ok(())
}
