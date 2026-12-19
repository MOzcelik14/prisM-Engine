//! Pure-Rust H.264/AVC Baseline [`Encoder`] implementation.
//!
//! Produces AVCC (`avcC`) extradata and length-prefixed AVCC packets compatible with
//! [`crate::h264::H264Decoder`], [`media_container::Mp4Muxer`], and standard players.

use std::collections::VecDeque;

use media_core::{
    CodecId, CodecParameters, MediaError, Packet, PacketFlags, Rational, Result, StreamId,
    VideoParameters,
};
use media_video::{PixelFormat, VideoFrame};

use crate::bitwriter::BitWriter;
use crate::decoder::DecodedFrame;
use crate::encoder::Encoder;
use crate::h264::cavlc_tables::{
    encode_coeff_token_exact, encode_run_before_exact, encode_total_zeros_exact,
};
use crate::h264::inter::{mc_chroma_plane, mc_luma_plane};
use crate::h264::macroblock::MacroblockContext;
use crate::h264::transform::{
    dequant_4x4, dequant_chroma_dc_scaled, dequant_luma_dc_scaled, hadamard_2x2, hadamard_4x4,
    idct_4x4,
};

/// Zig-zag scan order for 4x4 blocks (ITU-T H.264 Table 8-13).
const ZIGZAG_4X4: [usize; 16] = [0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15];

/// Forward quantization `MF` constants for 4x4 blocks (`qp % 6`, position class 0/1/2).
const QUANT_MF_4X4: [[i32; 3]; 6] = [
    [13107, 5243, 8066],
    [11916, 4660, 7490],
    [10082, 4194, 6554],
    [9362, 3647, 5825],
    [8192, 3355, 5243],
    [7282, 2893, 4559],
];

/// ITU-T H.264 Table 9-4: `me(v)` mapping for Inter `coded_block_pattern`.
const INTER_CBP_MAP: [u8; 48] = [
    0, 16, 1, 2, 4, 8, 32, 3, 5, 10, 12, 15, 47, 7, 11, 13, 14, 6, 9, 31, 35, 37, 42, 44, 33, 34,
    36, 40, 39, 43, 45, 46, 17, 18, 20, 24, 19, 21, 26, 28, 23, 27, 29, 30, 22, 25, 38, 41,
];

/// Configuration for [`H264Encoder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct H264EncoderConfig {
    /// Target frame width in pixels (must be > 0).
    pub width: u32,
    /// Target frame height in pixels (must be > 0).
    pub height: u32,
    /// Quantization parameter (`0` = lossless `I_PCM`, `1..=51` = `I_16x16` + CAVLC).
    pub qp: u8,
    /// Maximum frames between IDR keyframes (`>= 1`).
    pub keyframe_interval: u32,
}

impl H264EncoderConfig {
    /// Creates a default Baseline configuration (`qp = 26`, `keyframe_interval = 30`).
    pub const fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            qp: 26,
            keyframe_interval: 30,
        }
    }
}

/// Pure-Rust H.264/AVC Baseline Profile video encoder (`prism-h264-enc`).
pub struct H264Encoder {
    config: H264EncoderConfig,
    mb_w: usize,
    mb_h: usize,
    avcc: Vec<u8>,
    frame_num: u32,
    idr_pic_id: u32,
    pending: VecDeque<Packet>,
    flushed: bool,
    recon_y: Vec<u8>,
    recon_u: Vec<u8>,
    recon_v: Vec<u8>,
    ref_y: Vec<u8>,
    ref_u: Vec<u8>,
    ref_v: Vec<u8>,
    has_ref: bool,
    mb_ctx: MacroblockContext,
}

impl H264Encoder {
    /// Creates a new `H264Encoder` from `config`.
    pub fn new(config: H264EncoderConfig) -> Result<Self> {
        if config.width == 0 || config.height == 0 {
            return Err(MediaError::InvalidDimensions {
                width: config.width,
                height: config.height,
            });
        }
        let qp = config.qp.min(51);
        let keyframe_interval = config.keyframe_interval.max(1);
        let cfg = H264EncoderConfig {
            qp,
            keyframe_interval,
            ..config
        };

        let mb_w = (config.width as usize).div_ceil(16);
        let mb_h = (config.height as usize).div_ceil(16);
        let avcc = build_avcc_extradata(config.width, config.height, mb_w, mb_h);

        let y_len = mb_w * 16 * mb_h * 16;
        let c_len = mb_w * 8 * mb_h * 8;

        Ok(Self {
            config: cfg,
            mb_w,
            mb_h,
            avcc,
            frame_num: 0,
            idr_pic_id: 0,
            pending: VecDeque::new(),
            flushed: false,
            recon_y: vec![128; y_len],
            recon_u: vec![128; c_len],
            recon_v: vec![128; c_len],
            ref_y: vec![128; y_len],
            ref_u: vec![128; c_len],
            ref_v: vec![128; c_len],
            has_ref: false,
            mb_ctx: MacroblockContext::new(mb_w, mb_h, i32::from(qp)),
        })
    }

    /// Creates an `H264Encoder` from [`CodecParameters`] (`video` dimensions required).
    pub fn from_codec_parameters(params: &CodecParameters) -> Result<Self> {
        if params.codec_id != CodecId::H264 {
            return Err(MediaError::UnsupportedCodec(params.codec_id.clone()));
        }
        let video = params.video.as_ref().ok_or_else(|| {
            MediaError::InvalidData("H.264 encoder requires VideoParameters".to_owned())
        })?;
        Self::new(H264EncoderConfig::new(video.width, video.height))
    }

    /// Returns the AVCC (`avcC`) decoder configuration record bytes for MP4 muxing.
    pub fn avcc_extradata(&self) -> &[u8] {
        &self.avcc
    }

    /// Builds [`CodecParameters`] populated with dimensions and `avcC` extradata.
    pub fn codec_parameters(&self, fps_num: u32, fps_den: u32) -> CodecParameters {
        let mut params = CodecParameters::new(CodecId::H264);
        params.extra_data.clone_from(&self.avcc);
        params.video = Some(VideoParameters {
            width: self.config.width,
            height: self.config.height,
            frame_rate: Rational::new(fps_num, fps_den).ok(),
        });
        params
    }

    fn encode_video_frame(&mut self, vf: &VideoFrame) -> Result<Packet> {
        if vf.format != PixelFormat::Yuv420p {
            return Err(MediaError::UnsupportedFormat(format!(
                "H264Encoder requires Yuv420p, got {:?}",
                vf.format
            )));
        }
        if vf.width != self.config.width || vf.height != self.config.height {
            return Err(MediaError::InvalidDimensions {
                width: vf.width,
                height: vf.height,
            });
        }

        let is_idr = (self.frame_num % self.config.keyframe_interval) == 0;
        if is_idr {
            self.has_ref = false;
        }
        let use_p_slice = !is_idr && self.config.qp > 0 && self.has_ref;
        let frame_num_mod = if is_idr { 0 } else { self.frame_num & 0x0F };

        let mut bw = BitWriter::new();
        // Slice header (Baseline, pic_order_cnt_type == 2)
        bw.write_ue(0); // first_mb_in_slice
        bw.write_ue(if use_p_slice { 5 } else { 7 }); // slice_type = 5 (all-P) or 7 (all-I)
        bw.write_ue(0); // pic_parameter_set_id
        bw.write_bits(frame_num_mod, 4); // frame_num (log2_max_frame_num_minus4 = 0 -> 4 bits)
        if is_idr {
            bw.write_ue(self.idr_pic_id & 0xFFFF);
        }
        // pic_order_cnt_type == 2 -> no POC syntax elements in slice header
        if use_p_slice {
            bw.write_bit(false); // num_ref_idx_active_override_flag
            bw.write_bit(false); // ref_pic_list_modification_flag_l0
        }
        if is_idr {
            bw.write_bit(false); // no_output_of_prior_pics_flag
            bw.write_bit(false); // long_term_reference_flag
        } else {
            bw.write_bit(false); // adaptive_ref_pic_marking_mode_flag
        }
        let slice_qp_delta = i32::from(self.config.qp) - 26;
        bw.write_se(slice_qp_delta);
        bw.write_ue(1); // disable_deblocking_filter_idc = 1 (deblocking disabled for exactness)

        if self.config.qp == 0 {
            self.encode_ipcm_macroblocks(&mut bw, vf)?;
        } else if use_p_slice {
            self.encode_p_macroblocks(&mut bw, vf)?;
            std::mem::swap(&mut self.ref_y, &mut self.recon_y);
            std::mem::swap(&mut self.ref_u, &mut self.recon_u);
            std::mem::swap(&mut self.ref_v, &mut self.recon_v);
            self.has_ref = true;
        } else {
            self.encode_i16x16_macroblocks(&mut bw, vf)?;
            std::mem::swap(&mut self.ref_y, &mut self.recon_y);
            std::mem::swap(&mut self.ref_u, &mut self.recon_u);
            std::mem::swap(&mut self.ref_v, &mut self.recon_v);
            self.has_ref = true;
        }

        bw.write_rbsp_trailing_bits();
        let rbsp = bw.into_bytes();
        let nal_header = if is_idr { 0x65 } else { 0x41 };
        let nal = BitWriter::rbsp_to_nal(nal_header, &rbsp);

        let mut avcc_packet = Vec::with_capacity(4 + nal.len());
        let nal_len = u32::try_from(nal.len())
            .map_err(|_| MediaError::InvalidData("encoded H.264 NAL exceeds u32".to_owned()))?;
        avcc_packet.extend_from_slice(&nal_len.to_be_bytes());
        avcc_packet.extend_from_slice(&nal);

        self.frame_num = self.frame_num.wrapping_add(1);
        if is_idr {
            self.idr_pic_id = self.idr_pic_id.wrapping_add(1);
        }

        let mut pkt = Packet::new(StreamId(0), avcc_packet, vf.info.time_base);
        pkt.pts = vf.info.pts;
        pkt.dts = vf.info.pts;
        pkt.duration = vf.info.duration;
        if is_idr {
            pkt.flags = PacketFlags::KEYFRAME;
        }
        Ok(pkt)
    }

    fn encode_ipcm_macroblocks(&mut self, bw: &mut BitWriter, vf: &VideoFrame) -> Result<()> {
        let planes = vf.buffer.planes();
        if planes.len() < 3 {
            return Err(MediaError::InvalidData(
                "Yuv420p frame missing planes".to_owned(),
            ));
        }
        let y_p = &planes[0];
        let u_p = &planes[1];
        let v_p = &planes[2];
        let w = self.config.width as usize;
        let h = self.config.height as usize;
        let cw = w.div_ceil(2);
        let ch = h.div_ceil(2);

        for mb_y in 0..self.mb_h {
            for mb_x in 0..self.mb_w {
                bw.write_ue(25); // I_PCM
                bw.align_to_byte();

                for row in 0..16 {
                    let sy = (mb_y * 16 + row).min(h - 1);
                    let src_row = y_p.data();
                    let row_off = sy * y_p.stride();
                    for col in 0..16 {
                        let sx = (mb_x * 16 + col).min(w - 1);
                        bw.write_bits(u32::from(src_row[row_off + sx]), 8);
                    }
                }
                for plane_c in [u_p, v_p] {
                    let c_data = plane_c.data();
                    for row in 0..8 {
                        let sy = (mb_y * 8 + row).min(ch - 1);
                        let row_off = sy * plane_c.stride();
                        for col in 0..8 {
                            let sx = (mb_x * 8 + col).min(cw - 1);
                            bw.write_bits(u32::from(c_data[row_off + sx]), 8);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    #[allow(clippy::similar_names)]
    fn encode_i16x16_macroblocks(&mut self, bw: &mut BitWriter, vf: &VideoFrame) -> Result<()> {
        let planes = vf.buffer.planes();
        if planes.len() < 3 {
            return Err(MediaError::InvalidData(
                "Yuv420p frame missing planes".to_owned(),
            ));
        }
        let y_p = &planes[0];
        let u_p = &planes[1];
        let v_p = &planes[2];
        let w = self.config.width as usize;
        let h = self.config.height as usize;
        let cw = w.div_ceil(2);
        let ch = h.div_ceil(2);

        let qp = self.config.qp;
        let chroma_qp = chroma_qp_from_luma(qp);

        let mb_count = self.mb_w * self.mb_h;
        let mut nz_luma = vec![[0_u8; 16]; mb_count];
        let mut nz_cb = vec![[0_u8; 4]; mb_count];
        let mut nz_cr = vec![[0_u8; 4]; mb_count];

        for mb_y in 0..self.mb_h {
            for mb_x in 0..self.mb_w {
                self.encode_single_i16x16_mb(
                    bw,
                    y_p.data(),
                    y_p.stride(),
                    u_p.data(),
                    u_p.stride(),
                    v_p.data(),
                    v_p.stride(),
                    w,
                    h,
                    cw,
                    ch,
                    mb_x,
                    mb_y,
                    qp,
                    chroma_qp,
                    0,
                    &mut nz_luma,
                    &mut nz_cb,
                    &mut nz_cr,
                )?;
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments, clippy::similar_names)]
    fn encode_single_i16x16_mb(
        &mut self,
        bw: &mut BitWriter,
        y_data: &[u8],
        y_stride: usize,
        u_data: &[u8],
        u_stride: usize,
        v_data: &[u8],
        v_stride: usize,
        w: usize,
        h: usize,
        cw: usize,
        ch: usize,
        mb_x: usize,
        mb_y: usize,
        qp: u8,
        chroma_qp: u8,
        mb_type_offset: u32,
        nz_luma: &mut [[u8; 16]],
        nz_cb: &mut [[u8; 4]],
        nz_cr: &mut [[u8; 4]],
    ) -> Result<()> {
        let mb_idx = mb_y * self.mb_w + mb_x;
        let y_stride_r = self.mb_w * 16;
        let c_stride_r = self.mb_w * 8;
        let pred_y = dc_pred_16x16(&self.recon_y, y_stride_r, mb_x, mb_y);
        let pred_u = dc_pred_8x8(&self.recon_u, c_stride_r, mb_x, mb_y);
        let pred_v = dc_pred_8x8(&self.recon_v, c_stride_r, mb_x, mb_y);

        let (luma_dc, luma_ac, cbp_luma) = encode_luma_16x16_blocks(
            y_data,
            y_stride,
            w,
            h,
            mb_x,
            mb_y,
            pred_y,
            qp,
            &mut self.recon_y,
            y_stride_r,
        );
        let (u_dc, u_ac, has_u_dc, has_u_ac) = encode_chroma_8x8_blocks(
            u_data,
            u_stride,
            cw,
            ch,
            mb_x,
            mb_y,
            pred_u,
            chroma_qp,
            &mut self.recon_u,
            c_stride_r,
        );
        let (v_dc, v_ac, has_v_dc, has_v_ac) = encode_chroma_8x8_blocks(
            v_data,
            v_stride,
            cw,
            ch,
            mb_x,
            mb_y,
            pred_v,
            chroma_qp,
            &mut self.recon_v,
            c_stride_r,
        );

        let cbp_chroma: u32 = if has_u_ac || has_v_ac {
            2
        } else {
            u32::from(has_u_dc || has_v_dc)
        };
        let mb_type = mb_type_offset + 1 + 2 + 4 * cbp_chroma + if cbp_luma { 12 } else { 0 };
        bw.write_ue(mb_type);
        bw.write_se(0); // mb_qp_delta
        bw.write_ue(0); // intra_chroma_pred_mode = DC (0)

        let nc_dc = compute_nc(nz_luma, self.mb_w, mb_x, mb_y, 0);
        encode_cavlc_block(bw, &luma_dc, 16, nc_dc)?;

        if cbp_luma {
            for blk in 0..16 {
                let nc = compute_nc(nz_luma, self.mb_w, mb_x, mb_y, blk);
                let nnz = encode_cavlc_block(bw, &luma_ac[blk], 15, nc)?;
                nz_luma[mb_idx][blk] = nnz;
            }
        }

        if cbp_chroma >= 1 {
            encode_cavlc_block(bw, &u_dc, 4, -1)?;
            encode_cavlc_block(bw, &v_dc, 4, -1)?;
        }
        if cbp_chroma == 2 {
            for blk in 0..4 {
                let nc = compute_nc_chroma(nz_cb, self.mb_w, mb_x, mb_y, blk);
                nz_cb[mb_idx][blk] = encode_cavlc_block(bw, &u_ac[blk], 15, nc)?;
            }
            for blk in 0..4 {
                let nc = compute_nc_chroma(nz_cr, self.mb_w, mb_x, mb_y, blk);
                nz_cr[mb_idx][blk] = encode_cavlc_block(bw, &v_ac[blk], 15, nc)?;
            }
        }
        Ok(())
    }

    #[allow(clippy::similar_names, clippy::too_many_lines)]
    fn encode_p_macroblocks(&mut self, bw: &mut BitWriter, vf: &VideoFrame) -> Result<()> {
        let planes = vf.buffer.planes();
        if planes.len() < 3 {
            return Err(MediaError::InvalidData(
                "Yuv420p frame missing planes".to_owned(),
            ));
        }
        let y_p = &planes[0];
        let u_p = &planes[1];
        let v_p = &planes[2];
        let w = self.config.width as usize;
        let h = self.config.height as usize;
        let cw = w.div_ceil(2);
        let ch = h.div_ceil(2);

        let qp = self.config.qp;
        let chroma_qp = chroma_qp_from_luma(qp);
        let y_stride_r = self.mb_w * 16;
        let c_stride_r = self.mb_w * 8;
        let mb_count = self.mb_w * self.mb_h;

        self.mb_ctx.prepare(self.mb_w, self.mb_h, i32::from(qp));
        let mut nz_luma = vec![[0_u8; 16]; mb_count];
        let mut nz_cb = vec![[0_u8; 4]; mb_count];
        let mut nz_cr = vec![[0_u8; 4]; mb_count];
        let mut skip_run: u32 = 0;

        let max_skip_diff = (u32::from(qp) / 4).max(1);
        let max_skip_sad = u32::from(qp) * 12;

        for mb_y in 0..self.mb_h {
            for mb_x in 0..self.mb_w {
                let mb_idx = mb_y * self.mb_w + mb_x;
                let (skip_mvx, skip_mvy) = self.mb_ctx.predict_mv_pskip(mb_x, mb_y);

                // P_Skip check (supports any quarter-pel / half-pel / integer predicted MV)
                let (skip_sad, skip_max) = if skip_mvx % 4 == 0 && skip_mvy % 4 == 0 {
                    let sdx = (skip_mvx / 4) as isize;
                    let sdy = (skip_mvy / 4) as isize;
                    sad_and_max_luma_16x16(
                        y_p.data(),
                        y_p.stride(),
                        w,
                        h,
                        &self.ref_y,
                        y_stride_r,
                        mb_x,
                        mb_y,
                        sdx,
                        sdy,
                    )
                } else {
                    sad_and_max_luma_qpel(
                        y_p.data(),
                        y_p.stride(),
                        w,
                        h,
                        &self.ref_y,
                        y_stride_r,
                        self.mb_w * 16,
                        self.mb_h * 16,
                        mb_x,
                        mb_y,
                        skip_mvx,
                        skip_mvy,
                    )
                };
                if skip_max <= max_skip_diff && skip_sad <= max_skip_sad {
                    copy_ref_mb_to_recon(
                        &self.ref_y,
                        &self.ref_u,
                        &self.ref_v,
                        &mut self.recon_y,
                        &mut self.recon_u,
                        &mut self.recon_v,
                        y_stride_r,
                        c_stride_r,
                        self.mb_w,
                        self.mb_h,
                        mb_x,
                        mb_y,
                        skip_mvx,
                        skip_mvy,
                    );
                    self.mb_ctx
                        .set_rect_mv(mb_x, mb_y, 0, 0, 4, 4, (skip_mvx, skip_mvy), 0);
                    self.mb_ctx.mb_is_intra[mb_idx] = false;
                    skip_run += 1;
                    continue;
                }

                bw.write_ue(skip_run);
                skip_run = 0;

                // Stage 1: Coarse integer-pel ME over [-8..=8] step 2
                let mut best_dx = 0_isize;
                let mut best_dy = 0_isize;
                let (mut best_sad, _) = sad_and_max_luma_16x16(
                    y_p.data(),
                    y_p.stride(),
                    w,
                    h,
                    &self.ref_y,
                    y_stride_r,
                    mb_x,
                    mb_y,
                    0,
                    0,
                );
                if best_sad > 0 {
                    'me_coarse: for dy in [-8_isize, -6, -4, -2, 0, 2, 4, 6, 8] {
                        for dx in [-8_isize, -6, -4, -2, 0, 2, 4, 6, 8] {
                            if dx == 0 && dy == 0 {
                                continue;
                            }
                            let (sad, _) = sad_and_max_luma_16x16(
                                y_p.data(),
                                y_p.stride(),
                                w,
                                h,
                                &self.ref_y,
                                y_stride_r,
                                mb_x,
                                mb_y,
                                dx,
                                dy,
                            );
                            if sad < best_sad {
                                best_sad = sad;
                                best_dx = dx;
                                best_dy = dy;
                                if best_sad == 0 {
                                    break 'me_coarse;
                                }
                            }
                        }
                    }
                }

                // Stage 2: 1-pixel integer refinement around coarse best
                if best_sad > 0 {
                    let cx = best_dx;
                    let cy = best_dy;
                    'me_1px: for dy in (cy - 1)..=(cy + 1) {
                        for dx in (cx - 1)..=(cx + 1) {
                            if dx == cx && dy == cy {
                                continue;
                            }
                            let (sad, _) = sad_and_max_luma_16x16(
                                y_p.data(),
                                y_p.stride(),
                                w,
                                h,
                                &self.ref_y,
                                y_stride_r,
                                mb_x,
                                mb_y,
                                dx,
                                dy,
                            );
                            if sad < best_sad {
                                best_sad = sad;
                                best_dx = dx;
                                best_dy = dy;
                                if best_sad == 0 {
                                    break 'me_1px;
                                }
                            }
                        }
                    }
                }

                // Stage 3: Half-pel refinement (±2 quarter-pel units)
                let mut best_mvx = i32::try_from(best_dx * 4).unwrap_or(0);
                let mut best_mvy = i32::try_from(best_dy * 4).unwrap_or(0);
                if best_sad > 0 {
                    let base_mvx = best_mvx;
                    let base_mvy = best_mvy;
                    for (ox, oy) in [
                        (-2, 0),
                        (2, 0),
                        (0, -2),
                        (0, 2),
                        (-2, -2),
                        (2, -2),
                        (-2, 2),
                        (2, 2),
                    ] {
                        let cand_x = base_mvx + ox;
                        let cand_y = base_mvy + oy;
                        let (sad, _) = sad_and_max_luma_qpel(
                            y_p.data(),
                            y_p.stride(),
                            w,
                            h,
                            &self.ref_y,
                            y_stride_r,
                            self.mb_w * 16,
                            self.mb_h * 16,
                            mb_x,
                            mb_y,
                            cand_x,
                            cand_y,
                        );
                        if sad < best_sad {
                            best_sad = sad;
                            best_mvx = cand_x;
                            best_mvy = cand_y;
                            if best_sad == 0 {
                                break;
                            }
                        }
                    }
                }

                let dc_y = dc_pred_16x16(&self.recon_y, y_stride_r, mb_x, mb_y);
                let intra_sad = sad_luma_dc_16x16(y_p.data(), y_p.stride(), w, h, mb_x, mb_y, dc_y);

                if best_sad <= intra_sad.saturating_add(32) {
                    // Encode P_L0_16x16 (mb_type = 0)
                    bw.write_ue(0);
                    let mv_x = best_mvx;
                    let mv_y = best_mvy;
                    let (mvp_x, mvp_y) = self.mb_ctx.predict_mv_4x4(mb_x, mb_y, 0, 0, 4, 0);
                    bw.write_se(mv_x - mvp_x);
                    bw.write_se(mv_y - mvp_y);
                    self.mb_ctx
                        .set_rect_mv(mb_x, mb_y, 0, 0, 4, 4, (mv_x, mv_y), 0);
                    self.mb_ctx.mb_is_intra[mb_idx] = false;

                    copy_ref_mb_to_recon(
                        &self.ref_y,
                        &self.ref_u,
                        &self.ref_v,
                        &mut self.recon_y,
                        &mut self.recon_u,
                        &mut self.recon_v,
                        y_stride_r,
                        c_stride_r,
                        self.mb_w,
                        self.mb_h,
                        mb_x,
                        mb_y,
                        mv_x,
                        mv_y,
                    );

                    let (luma_blocks, cbp_luma) = encode_inter_luma_blocks(
                        y_p.data(),
                        y_p.stride(),
                        w,
                        h,
                        mb_x,
                        mb_y,
                        qp,
                        &mut self.recon_y,
                        y_stride_r,
                    );
                    let (u_dc, u_ac, has_u_dc, has_u_ac) = encode_inter_chroma_blocks(
                        u_p.data(),
                        u_p.stride(),
                        cw,
                        ch,
                        mb_x,
                        mb_y,
                        chroma_qp,
                        &mut self.recon_u,
                        c_stride_r,
                    );
                    let (v_dc, v_ac, has_v_dc, has_v_ac) = encode_inter_chroma_blocks(
                        v_p.data(),
                        v_p.stride(),
                        cw,
                        ch,
                        mb_x,
                        mb_y,
                        chroma_qp,
                        &mut self.recon_v,
                        c_stride_r,
                    );
                    let cbp_chroma: u8 = if has_u_ac || has_v_ac {
                        2
                    } else {
                        u8::from(has_u_dc || has_v_dc)
                    };
                    let cbp = (cbp_chroma << 4) | cbp_luma;
                    let cbp_code = INTER_CBP_MAP.iter().position(|&v| v == cbp).unwrap_or(0);
                    bw.write_ue(u32::try_from(cbp_code).unwrap_or(0));

                    if cbp != 0 {
                        bw.write_se(0); // mb_qp_delta
                        for (blk, coeffs) in luma_blocks.iter().enumerate() {
                            let i8x8 = blk / 4;
                            if (cbp_luma & (1 << i8x8)) == 0 {
                                continue;
                            }
                            let nc = compute_nc(&nz_luma, self.mb_w, mb_x, mb_y, blk);
                            nz_luma[mb_idx][blk] = encode_cavlc_block(bw, coeffs, 16, nc)?;
                        }
                        if cbp_chroma >= 1 {
                            encode_cavlc_block(bw, &u_dc, 4, -1)?;
                            encode_cavlc_block(bw, &v_dc, 4, -1)?;
                        }
                        if cbp_chroma == 2 {
                            for blk in 0..4 {
                                let nc = compute_nc_chroma(&nz_cb, self.mb_w, mb_x, mb_y, blk);
                                nz_cb[mb_idx][blk] = encode_cavlc_block(bw, &u_ac[blk], 15, nc)?;
                            }
                            for blk in 0..4 {
                                let nc = compute_nc_chroma(&nz_cr, self.mb_w, mb_x, mb_y, blk);
                                nz_cr[mb_idx][blk] = encode_cavlc_block(bw, &v_ac[blk], 15, nc)?;
                            }
                        }
                    }
                } else {
                    self.mb_ctx.set_rect_mv(mb_x, mb_y, 0, 0, 4, 4, (0, 0), -1);
                    self.mb_ctx.mb_is_intra[mb_idx] = true;
                    self.encode_single_i16x16_mb(
                        bw,
                        y_p.data(),
                        y_p.stride(),
                        u_p.data(),
                        u_p.stride(),
                        v_p.data(),
                        v_p.stride(),
                        w,
                        h,
                        cw,
                        ch,
                        mb_x,
                        mb_y,
                        qp,
                        chroma_qp,
                        5,
                        &mut nz_luma,
                        &mut nz_cb,
                        &mut nz_cr,
                    )?;
                }
            }
        }
        if skip_run > 0 {
            bw.write_ue(skip_run);
        }
        Ok(())
    }
}

impl Encoder for H264Encoder {
    fn codec_id(&self) -> CodecId {
        CodecId::H264
    }

    fn send_frame(&mut self, frame: &DecodedFrame) -> Result<()> {
        if self.flushed {
            return Err(MediaError::InvalidData(
                "H264Encoder received frame after flush".to_owned(),
            ));
        }
        let DecodedFrame::Video(vf) = frame else {
            return Err(MediaError::UnsupportedFormat(
                "H264Encoder only accepts Video frames".to_owned(),
            ));
        };
        let pkt = self.encode_video_frame(vf)?;
        self.pending.push_back(pkt);
        Ok(())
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

fn build_avcc_extradata(width: u32, height: u32, mb_w: usize, mb_h: usize) -> Vec<u8> {
    let mut sps_bw = BitWriter::new();
    let profile_idc = 66_u32; // Baseline
    let compat = 0xC0_u32; // constraint_set0_flag | constraint_set1_flag
    let level_idc = if mb_w * mb_h > 3600 { 40 } else { 31 };

    sps_bw.write_bits(profile_idc, 8);
    sps_bw.write_bits(compat, 8);
    sps_bw.write_bits(level_idc, 8);
    sps_bw.write_ue(0); // seq_parameter_set_id
    sps_bw.write_ue(0); // log2_max_frame_num_minus4
    sps_bw.write_ue(2); // pic_order_cnt_type = 2
    sps_bw.write_ue(1); // max_num_ref_frames
    sps_bw.write_bit(false); // gaps_in_frame_num_value_allowed_flag
    sps_bw.write_ue(u32::try_from(mb_w - 1).unwrap_or(0));
    sps_bw.write_ue(u32::try_from(mb_h - 1).unwrap_or(0));
    sps_bw.write_bit(true); // frame_mbs_only_flag
    sps_bw.write_bit(false); // direct_8x8_inference_flag

    let pad_w = mb_w * 16 - width as usize;
    let pad_h = mb_h * 16 - height as usize;
    if pad_w > 0 || pad_h > 0 {
        sps_bw.write_bit(true); // frame_cropping_flag
        sps_bw.write_ue(0); // left
        sps_bw.write_ue(u32::try_from(pad_w / 2).unwrap_or(0)); // right
        sps_bw.write_ue(0); // top
        sps_bw.write_ue(u32::try_from(pad_h / 2).unwrap_or(0)); // bottom
    } else {
        sps_bw.write_bit(false);
    }
    sps_bw.write_bit(false); // vui_parameters_present_flag
    sps_bw.write_rbsp_trailing_bits();
    let sps_nal = BitWriter::rbsp_to_nal(0x67, &sps_bw.into_bytes());

    let mut pps_bw = BitWriter::new();
    pps_bw.write_ue(0); // pic_parameter_set_id
    pps_bw.write_ue(0); // seq_parameter_set_id
    pps_bw.write_bit(false); // entropy_coding_mode_flag (CAVLC)
    pps_bw.write_bit(false); // bottom_field_pic_order_in_frame_present_flag
    pps_bw.write_ue(0); // num_slice_groups_minus1
    pps_bw.write_ue(0); // num_ref_idx_l0_default_active_minus1
    pps_bw.write_ue(0); // num_ref_idx_l1_default_active_minus1
    pps_bw.write_bit(false); // weighted_pred_flag
    pps_bw.write_bits(0, 2); // weighted_bipred_idc
    pps_bw.write_se(0); // pic_init_qp_minus26
    pps_bw.write_se(0); // pic_init_qs_minus26
    pps_bw.write_se(0); // chroma_qp_index_offset
    pps_bw.write_bit(true); // deblocking_filter_control_present_flag
    pps_bw.write_bit(false); // constrained_intra_pred_flag
    pps_bw.write_bit(false); // redundant_pic_cnt_present_flag
    pps_bw.write_rbsp_trailing_bits();
    let pps_nal = BitWriter::rbsp_to_nal(0x68, &pps_bw.into_bytes());

    let sps_len = u16::try_from(sps_nal.len()).unwrap_or(0);
    let pps_len = u16::try_from(pps_nal.len()).unwrap_or(0);
    let mut avcc = Vec::with_capacity(11 + sps_nal.len() + pps_nal.len());
    avcc.push(1); // configurationVersion
    avcc.push(66); // AVCProfileIndication
    avcc.push(0xC0); // profile_compatibility
    avcc.push(u8::try_from(level_idc).unwrap_or(31));
    avcc.push(0xFF); // 4-byte NALU length minus one = 3
    avcc.push(0xE1); // numOfSequenceParameterSets = 1
    avcc.extend_from_slice(&sps_len.to_be_bytes());
    avcc.extend_from_slice(&sps_nal);
    avcc.push(1); // numOfPictureParameterSets = 1
    avcc.extend_from_slice(&pps_len.to_be_bytes());
    avcc.extend_from_slice(&pps_nal);
    avcc
}

fn dc_pred_16x16(recon: &[u8], stride: usize, mb_x: usize, mb_y: usize) -> u8 {
    let mut sum = 0_u32;
    let mut count = 0_u32;
    if mb_y > 0 {
        let top_row = (mb_y * 16 - 1) * stride + mb_x * 16;
        for col in 0..16 {
            sum += u32::from(recon[top_row + col]);
        }
        count += 16;
    }
    if mb_x > 0 {
        let left_col = mb_x * 16 - 1;
        for row in 0..16 {
            sum += u32::from(recon[(mb_y * 16 + row) * stride + left_col]);
        }
        count += 16;
    }
    (sum + count / 2)
        .checked_div(count)
        .and_then(|v| u8::try_from(v).ok())
        .unwrap_or(128)
}

fn dc_pred_8x8(recon: &[u8], stride: usize, mb_x: usize, mb_y: usize) -> [u8; 4] {
    // Simplified uniform DC for 8x8 chroma (matches Intra_Chroma_DC when both or neither available;
    // for exact ITU-T 8.3.4.4 per-4x4 subblock DC, compute each 4x4 subblock).
    let mut out = [128_u8; 4];
    for sb_y in 0..2 {
        for sb_x in 0..2 {
            let mut sum = 0_u32;
            let mut count = 0_u32;
            let has_top = mb_y > 0;
            let has_left = mb_x > 0;
            let use_top = has_top && (sb_x == 0 || sb_y == 0 || !has_left);
            let use_left = has_left && (sb_y == 0 || sb_x == 1 || !has_top);
            if use_top {
                let top_row = (mb_y * 8 - 1) * stride + mb_x * 8 + sb_x * 4;
                for col in 0..4 {
                    sum += u32::from(recon[top_row + col]);
                }
                count += 4;
            }
            if use_left {
                let left_col = mb_x * 8 - 1;
                for row in 0..4 {
                    sum += u32::from(recon[(mb_y * 8 + sb_y * 4 + row) * stride + left_col]);
                }
                count += 4;
            }
            if let Some(avg) = (sum + count / 2).checked_div(count) {
                out[sb_y * 2 + sb_x] = u8::try_from(avg).unwrap_or(128);
            }
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn encode_luma_16x16_blocks(
    src: &[u8],
    src_stride: usize,
    w: usize,
    h: usize,
    mb_x: usize,
    mb_y: usize,
    pred: u8,
    qp: u8,
    recon: &mut [u8],
    recon_stride: usize,
) -> ([i32; 16], [[i32; 16]; 16], bool) {
    // 4x4 block raster-to-scan mapping used in H.264 16x16 luma
    const BLK_XY: [(usize, usize); 16] = [
        (0, 0),
        (1, 0),
        (0, 1),
        (1, 1),
        (2, 0),
        (3, 0),
        (2, 1),
        (3, 1),
        (0, 2),
        (1, 2),
        (0, 3),
        (1, 3),
        (2, 2),
        (3, 2),
        (2, 3),
        (3, 3),
    ];

    let mut dc_coeffs = [0_i32; 16];
    let mut ac_blocks = [[0_i32; 16]; 16];
    let mut has_ac = false;

    for (blk_idx, &(bx, by)) in BLK_XY.iter().enumerate() {
        let mut res = [0_i32; 16];
        for r in 0..4 {
            let sy = (mb_y * 16 + by * 4 + r).min(h - 1);
            for c in 0..4 {
                let sx = (mb_x * 16 + bx * 4 + c).min(w - 1);
                res[r * 4 + c] = i32::from(src[sy * src_stride + sx]) - i32::from(pred);
            }
        }
        let dct = fdct_4x4(&res);
        // Raster index for DC 4x4 block
        dc_coeffs[by * 4 + bx] = dct[0];
        let mut q = quant_4x4(&dct, qp, true);
        q[0] = 0;
        for (scan_i, &raster_i) in ZIGZAG_4X4.iter().enumerate().skip(1) {
            let val = q[raster_i];
            ac_blocks[blk_idx][scan_i - 1] = val;
            if val != 0 {
                has_ac = true;
            }
        }
    }

    // Forward Hadamard + quantize 4x4 luma DC
    let mut dc_had = forward_hadamard_4x4(&dc_coeffs);
    let q_dc = quant_4x4_dc(&dc_had, qp);
    let mut dc_scan = [0_i32; 16];
    for (scan_i, &raster_i) in ZIGZAG_4X4.iter().enumerate() {
        dc_scan[scan_i] = q_dc[raster_i];
    }

    // Reconstruct locally to match decoder exactly
    dc_had = hadamard_4x4(&q_dc);
    dequant_luma_dc_scaled(&mut dc_had, qp, 16);

    for (blk_idx, &(bx, by)) in BLK_XY.iter().enumerate() {
        let mut coeffs = [0_i32; 16];
        if has_ac {
            for (scan_i, &raster_i) in ZIGZAG_4X4.iter().enumerate().skip(1) {
                coeffs[raster_i] = ac_blocks[blk_idx][scan_i - 1];
            }
            dequant_4x4(&mut coeffs, qp, true);
        }
        coeffs[0] = dc_had[by * 4 + bx];
        let mut inv = [0_i32; 16];
        idct_4x4(&coeffs, &mut inv);
        for r in 0..4 {
            let ry = mb_y * 16 + by * 4 + r;
            for c in 0..4 {
                let rx = mb_x * 16 + bx * 4 + c;
                let val = (i32::from(pred) + inv[r * 4 + c]).clamp(0, 255);
                recon[ry * recon_stride + rx] = u8::try_from(val).unwrap_or(0);
            }
        }
    }

    (dc_scan, ac_blocks, has_ac)
}

#[allow(clippy::too_many_arguments, clippy::similar_names)]
fn encode_chroma_8x8_blocks(
    src: &[u8],
    src_stride: usize,
    cw: usize,
    ch: usize,
    mb_x: usize,
    mb_y: usize,
    pred: [u8; 4],
    chroma_qp: u8,
    recon: &mut [u8],
    recon_stride: usize,
) -> ([i32; 4], [[i32; 16]; 4], bool, bool) {
    let mut dc = [0_i32; 4];
    let mut ac = [[0_i32; 16]; 4];
    let mut has_ac = false;

    for blk in 0..4 {
        let bx = blk % 2;
        let by = blk / 2;
        let mut res = [0_i32; 16];
        for r in 0..4 {
            let sy = (mb_y * 8 + by * 4 + r).min(ch - 1);
            for c in 0..4 {
                let sx = (mb_x * 8 + bx * 4 + c).min(cw - 1);
                res[r * 4 + c] = i32::from(src[sy * src_stride + sx]) - i32::from(pred[blk]);
            }
        }
        let dct = fdct_4x4(&res);
        dc[blk] = dct[0];
        let mut q = quant_4x4(&dct, chroma_qp, true);
        q[0] = 0;
        for (scan_i, &raster_i) in ZIGZAG_4X4.iter().enumerate().skip(1) {
            let val = q[raster_i];
            ac[blk][scan_i - 1] = val;
            if val != 0 {
                has_ac = true;
            }
        }
    }

    let mut dc_had = [
        dc[0] + dc[1] + dc[2] + dc[3],
        dc[0] - dc[1] + dc[2] - dc[3],
        dc[0] + dc[1] - dc[2] - dc[3],
        dc[0] - dc[1] - dc[2] + dc[3],
    ];
    let q_dc = quant_2x2_dc(&dc_had, chroma_qp);
    let has_dc = q_dc.iter().any(|&v| v != 0);

    dc_had = hadamard_2x2(&q_dc);
    dequant_chroma_dc_scaled(&mut dc_had, chroma_qp, 16);

    for blk in 0..4 {
        let bx = blk % 2;
        let by = blk / 2;
        let mut coeffs = [0_i32; 16];
        if has_ac {
            for (scan_i, &raster_i) in ZIGZAG_4X4.iter().enumerate().skip(1) {
                coeffs[raster_i] = ac[blk][scan_i - 1];
            }
            dequant_4x4(&mut coeffs, chroma_qp, true);
        }
        coeffs[0] = dc_had[blk];
        let mut inv = [0_i32; 16];
        idct_4x4(&coeffs, &mut inv);
        for r in 0..4 {
            let ry = mb_y * 8 + by * 4 + r;
            for c in 0..4 {
                let rx = mb_x * 8 + bx * 4 + c;
                let val = (i32::from(pred[blk]) + inv[r * 4 + c]).clamp(0, 255);
                recon[ry * recon_stride + rx] = u8::try_from(val).unwrap_or(0);
            }
        }
    }

    (q_dc, ac, has_dc, has_ac)
}

fn fdct_4x4(input: &[i32; 16]) -> [i32; 16] {
    let mut tmp = [0_i32; 16];
    for r in 0..4 {
        let i = r * 4;
        let s03 = input[i] + input[i + 3];
        let d03 = input[i] - input[i + 3];
        let s12 = input[i + 1] + input[i + 2];
        let d12 = input[i + 1] - input[i + 2];
        tmp[i] = s03 + s12;
        tmp[i + 1] = (d03 << 1) + d12;
        tmp[i + 2] = s03 - s12;
        tmp[i + 3] = d03 - (d12 << 1);
    }
    let mut out = [0_i32; 16];
    for c in 0..4 {
        let s03 = tmp[c] + tmp[12 + c];
        let d03 = tmp[c] - tmp[12 + c];
        let s12 = tmp[4 + c] + tmp[8 + c];
        let d12 = tmp[4 + c] - tmp[8 + c];
        out[c] = s03 + s12;
        out[4 + c] = (d03 << 1) + d12;
        out[8 + c] = s03 - s12;
        out[12 + c] = d03 - (d12 << 1);
    }
    out
}

fn forward_hadamard_4x4(input: &[i32; 16]) -> [i32; 16] {
    let mut tmp = [0_i32; 16];
    for r in 0..4 {
        let i = r * 4;
        let s03 = input[i] + input[i + 3];
        let d03 = input[i] - input[i + 3];
        let s12 = input[i + 1] + input[i + 2];
        let d12 = input[i + 1] - input[i + 2];
        tmp[i] = s03 + s12;
        tmp[i + 1] = d03 + d12;
        tmp[i + 2] = s03 - s12;
        tmp[i + 3] = d03 - d12;
    }
    let mut out = [0_i32; 16];
    for c in 0..4 {
        let s03 = tmp[c] + tmp[12 + c];
        let d03 = tmp[c] - tmp[12 + c];
        let s12 = tmp[4 + c] + tmp[8 + c];
        let d12 = tmp[4 + c] - tmp[8 + c];
        out[c] = (s03 + s12) >> 1;
        out[4 + c] = (d03 + d12) >> 1;
        out[8 + c] = (s03 - s12) >> 1;
        out[12 + c] = (d03 - d12) >> 1;
    }
    out
}

fn quant_4x4(coeffs: &[i32; 16], qp: u8, skip_dc: bool) -> [i32; 16] {
    let qp_per = usize::from(qp / 6);
    let qp_rem = usize::from(qp % 6);
    let qbits = 15 + qp_per;
    let f = (1_i32 << qbits) / 3;
    let mut out = [0_i32; 16];
    for i in 0..16 {
        if skip_dc && i == 0 {
            continue;
        }
        let r = i / 4;
        let c = i % 4;
        let class = match (r & 1, c & 1) {
            (0, 0) => 0,
            (1, 1) => 1,
            _ => 2,
        };
        let mf = QUANT_MF_4X4[qp_rem][class];
        let abs_v = (coeffs[i].abs() * mf + f) >> qbits;
        out[i] = if coeffs[i] < 0 { -abs_v } else { abs_v };
    }
    out
}

fn quant_4x4_dc(coeffs: &[i32; 16], qp: u8) -> [i32; 16] {
    let qp_per = usize::from(qp / 6);
    let qp_rem = usize::from(qp % 6);
    let qbits = 16 + qp_per;
    let f = (1_i32 << qbits) / 3;
    let mf = QUANT_MF_4X4[qp_rem][0];
    let mut out = [0_i32; 16];
    for i in 0..16 {
        let abs_v = (coeffs[i].abs() * mf + f) >> qbits;
        out[i] = if coeffs[i] < 0 { -abs_v } else { abs_v };
    }
    out
}

fn quant_2x2_dc(coeffs: &[i32; 4], qp: u8) -> [i32; 4] {
    let qp_per = usize::from(qp / 6);
    let qp_rem = usize::from(qp % 6);
    let qbits = 16 + qp_per;
    let f = (1_i32 << qbits) / 3;
    let mf = QUANT_MF_4X4[qp_rem][0];
    let mut out = [0_i32; 4];
    for i in 0..4 {
        let abs_v = (coeffs[i].abs() * mf + f) >> qbits;
        out[i] = if coeffs[i] < 0 { -abs_v } else { abs_v };
    }
    out
}

fn chroma_qp_from_luma(qp: u8) -> u8 {
    const CHROMA_QP: [u8; 52] = [
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24,
        25, 26, 27, 28, 29, 29, 30, 31, 32, 32, 33, 34, 34, 35, 35, 36, 36, 37, 37, 37, 38, 38, 38,
        39, 39, 39, 39,
    ];
    CHROMA_QP[usize::from(qp.min(51))]
}

fn compute_nc(nz: &[[u8; 16]], mb_w: usize, mb_x: usize, mb_y: usize, blk: usize) -> i8 {
    let bx = (blk & 1) + ((blk >> 2) & 1) * 2;
    let by = ((blk >> 1) & 1) + ((blk >> 3) & 1) * 2;
    let block_idx_at =
        |x: usize, y: usize| -> usize { (y & 1) * 2 + (x & 1) + (y >> 1) * 8 + (x >> 1) * 4 };

    let left = if bx > 0 {
        Some(nz[mb_y * mb_w + mb_x][block_idx_at(bx - 1, by)])
    } else if mb_x > 0 {
        Some(nz[mb_y * mb_w + (mb_x - 1)][block_idx_at(3, by)])
    } else {
        None
    };
    let top = if by > 0 {
        Some(nz[mb_y * mb_w + mb_x][block_idx_at(bx, by - 1)])
    } else if mb_y > 0 {
        Some(nz[(mb_y - 1) * mb_w + mb_x][block_idx_at(bx, 3)])
    } else {
        None
    };

    let val = match (left, top) {
        (Some(a), Some(b)) => (u16::from(a) + u16::from(b) + 1) >> 1,
        (Some(a), None) | (None, Some(a)) => u16::from(a),
        (None, None) => 0,
    };
    i8::try_from(val).unwrap_or(16)
}

fn compute_nc_chroma(nz: &[[u8; 4]], mb_w: usize, mb_x: usize, mb_y: usize, blk: usize) -> i8 {
    let bx = blk % 2;
    let by = blk / 2;
    let left = if bx > 0 {
        Some(nz[mb_y * mb_w + mb_x][by * 2])
    } else if mb_x > 0 {
        Some(nz[mb_y * mb_w + (mb_x - 1)][by * 2 + 1])
    } else {
        None
    };
    let top = if by > 0 {
        Some(nz[mb_y * mb_w + mb_x][bx])
    } else if mb_y > 0 {
        Some(nz[(mb_y - 1) * mb_w + mb_x][2 + bx])
    } else {
        None
    };
    let val = match (left, top) {
        (Some(a), Some(b)) => (u16::from(a) + u16::from(b) + 1) >> 1,
        (Some(a), None) | (None, Some(a)) => u16::from(a),
        (None, None) => 0,
    };
    i8::try_from(val).unwrap_or(16)
}

fn encode_cavlc_block(
    bw: &mut BitWriter,
    coeffs: &[i32],
    max_num_coeff: usize,
    n_c: i8,
) -> Result<u8> {
    let mut nz_positions = Vec::new();
    for (idx, &val) in coeffs.iter().take(max_num_coeff).enumerate() {
        if val != 0 {
            nz_positions.push((idx, val));
        }
    }
    let total_coeff = nz_positions.len();
    if total_coeff == 0 {
        encode_coeff_token_exact(bw, n_c, 0, 0)?;
        return Ok(0);
    }

    // Count trailing ones (up to 3) from highest frequency down
    let mut trailing_ones = 0_usize;
    for &(_, val) in nz_positions.iter().rev() {
        if val.abs() == 1 && trailing_ones < 3 {
            trailing_ones += 1;
        } else {
            break;
        }
    }

    encode_coeff_token_exact(
        bw,
        n_c,
        u8::try_from(total_coeff).unwrap_or(16),
        u8::try_from(trailing_ones).unwrap_or(3),
    )?;

    // Trailing ones sign flags (reverse scan order)
    for &(_, val) in nz_positions.iter().rev().take(trailing_ones) {
        bw.write_bit(val < 0);
    }

    // Remaining non-zero levels in reverse scan order
    let mut suffix_length: u8 = u8::from(total_coeff > 10 && trailing_ones < 3);
    let rem_count = total_coeff - trailing_ones;
    for (idx, &(_, val)) in nz_positions
        .iter()
        .rev()
        .skip(trailing_ones)
        .take(rem_count)
        .enumerate()
    {
        let level_code = if val > 0 {
            u32::try_from((val - 1) * 2).unwrap_or(0)
        } else {
            u32::try_from((-val - 1) * 2 + 1).unwrap_or(1)
        };
        let adj_code = if idx == 0 && trailing_ones < 3 {
            level_code.saturating_sub(2)
        } else {
            level_code
        };

        let (prefix, suffix, suffix_len) = encode_level_vlc(adj_code, suffix_length);
        for _ in 0..prefix {
            bw.write_bit(false);
        }
        bw.write_bit(true);
        if suffix_len > 0 {
            bw.write_bits(suffix, suffix_len);
        }

        if suffix_length == 0 {
            suffix_length = 1;
        }
        let threshold = 3_i32 << (suffix_length - 1);
        if val.abs() > threshold && suffix_length < 6 {
            suffix_length += 1;
        }
    }

    let last_pos = nz_positions[total_coeff - 1].0;
    let total_zeros = last_pos + 1 - total_coeff;
    if total_coeff < max_num_coeff {
        encode_total_zeros_exact(bw, total_coeff, max_num_coeff, total_zeros)?;
    }

    let mut zeros_left = total_zeros;
    for i in (1..total_coeff).rev() {
        if zeros_left == 0 {
            break;
        }
        let run = nz_positions[i].0 - nz_positions[i - 1].0 - 1;
        encode_run_before_exact(bw, zeros_left, run);
        zeros_left -= run;
    }

    Ok(u8::try_from(total_coeff).unwrap_or(16))
}

fn encode_level_vlc(level_code: u32, suffix_length: u8) -> (u32, u32, u8) {
    if suffix_length == 0 {
        if level_code < 14 {
            return (level_code, 0, 0);
        }
        if level_code < 30 {
            return (14, level_code - 14, 4);
        }
        return (15, level_code - 30, 12);
    }

    let prefix_limit = 15_u32 << suffix_length;
    if level_code < prefix_limit {
        let prefix = level_code >> suffix_length;
        let mask = (1_u32 << suffix_length) - 1;
        (prefix, level_code & mask, suffix_length)
    } else {
        (15, level_code - prefix_limit, 12)
    }
}

#[allow(
    clippy::too_many_arguments,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss
)]
fn sad_and_max_luma_16x16(
    src_y: &[u8],
    src_stride: usize,
    w: usize,
    h: usize,
    ref_y: &[u8],
    ref_stride: usize,
    mb_x: usize,
    mb_y: usize,
    dx: isize,
    dy: isize,
) -> (u32, u32) {
    let ref_w = ref_stride as isize;
    let ref_h = (ref_y.len() / ref_stride.max(1)) as isize;
    let base_x = (mb_x * 16) as isize;
    let base_y = (mb_y * 16) as isize;
    let rx0 = base_x + dx;
    let ry0 = base_y + dy;

    if mb_x * 16 + 16 <= w
        && mb_y * 16 + 16 <= h
        && rx0 >= 0
        && ry0 >= 0
        && rx0 + 16 <= ref_w
        && ry0 + 16 <= ref_h
    {
        let sx = mb_x * 16;
        let sy = mb_y * 16;
        let ux = rx0 as usize;
        let uy = ry0 as usize;
        let mut sad = 0_u32;
        let mut max_diff = 0_u32;
        for r in 0..16_usize {
            let s_row = &src_y[(sy + r) * src_stride + sx..(sy + r) * src_stride + sx + 16];
            let r_row = &ref_y[(uy + r) * ref_stride + ux..(uy + r) * ref_stride + ux + 16];
            for (&a, &b) in s_row.iter().zip(r_row.iter()) {
                let diff = u32::from(a.abs_diff(b));
                sad += diff;
                max_diff = max_diff.max(diff);
            }
        }
        return (sad, max_diff);
    }

    let mut sad = 0_u32;
    let mut max_diff = 0_u32;
    for r in 0..16_usize {
        let sy = (mb_y * 16 + r).min(h - 1);
        let ry = (ry0 + r as isize).clamp(0, ref_h - 1) as usize;
        let src_row = &src_y[sy * src_stride..];
        let ref_row = &ref_y[ry * ref_stride..];
        for c in 0..16_usize {
            let sx = (mb_x * 16 + c).min(w - 1);
            let rx = (rx0 + c as isize).clamp(0, ref_w - 1) as usize;
            let diff = src_row[sx].abs_diff(ref_row[rx]);
            sad += u32::from(diff);
            max_diff = max_diff.max(u32::from(diff));
        }
    }
    (sad, max_diff)
}

fn sad_luma_dc_16x16(
    src_y: &[u8],
    src_stride: usize,
    w: usize,
    h: usize,
    mb_x: usize,
    mb_y: usize,
    dc: u8,
) -> u32 {
    if mb_x * 16 + 16 <= w && mb_y * 16 + 16 <= h {
        let sx = mb_x * 16;
        let sy = mb_y * 16;
        let mut sad = 0_u32;
        for r in 0..16_usize {
            let s_row = &src_y[(sy + r) * src_stride + sx..(sy + r) * src_stride + sx + 16];
            for &a in s_row {
                sad += u32::from(a.abs_diff(dc));
            }
        }
        return sad;
    }
    let mut sad = 0_u32;
    for r in 0..16_usize {
        let sy = (mb_y * 16 + r).min(h - 1);
        let src_row = &src_y[sy * src_stride..];
        for c in 0..16_usize {
            let sx = (mb_x * 16 + c).min(w - 1);
            sad += u32::from(src_row[sx].abs_diff(dc));
        }
    }
    sad
}

#[allow(
    clippy::too_many_arguments,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::similar_names
)]
fn sad_and_max_luma_qpel(
    src_y: &[u8],
    src_stride: usize,
    w: usize,
    h: usize,
    ref_y: &[u8],
    ref_stride: usize,
    ref_w: usize,
    ref_h: usize,
    mb_x: usize,
    mb_y: usize,
    mv_x: i32,
    mv_y: i32,
) -> (u32, u32) {
    let mut pred = [0_u8; 256];
    mc_luma_plane(
        ref_y,
        ref_stride,
        ref_w,
        ref_h,
        (mb_x * 16) as isize,
        (mb_y * 16) as isize,
        16,
        16,
        mv_x,
        mv_y,
        &mut pred,
    );
    let mut sad = 0_u32;
    let mut max_diff = 0_u32;
    if mb_x * 16 + 16 <= w && mb_y * 16 + 16 <= h {
        let sx = mb_x * 16;
        let sy = mb_y * 16;
        for r in 0..16_usize {
            let s_row = &src_y[(sy + r) * src_stride + sx..(sy + r) * src_stride + sx + 16];
            let p_row = &pred[r * 16..r * 16 + 16];
            for (&a, &b) in s_row.iter().zip(p_row.iter()) {
                let diff = u32::from(a.abs_diff(b));
                sad += diff;
                max_diff = max_diff.max(diff);
            }
        }
        return (sad, max_diff);
    }
    for r in 0..16_usize {
        let sy = (mb_y * 16 + r).min(h - 1);
        let src_row = &src_y[sy * src_stride..];
        let pred_row = &pred[r * 16..];
        for (c, &p) in pred_row.iter().enumerate().take(16) {
            let sx = (mb_x * 16 + c).min(w - 1);
            let diff = src_row[sx].abs_diff(p);
            sad += u32::from(diff);
            max_diff = max_diff.max(u32::from(diff));
        }
    }
    (sad, max_diff)
}

#[allow(
    clippy::too_many_arguments,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::similar_names
)]
fn copy_ref_mb_to_recon(
    ref_y: &[u8],
    ref_u: &[u8],
    ref_v: &[u8],
    recon_y: &mut [u8],
    recon_u: &mut [u8],
    recon_v: &mut [u8],
    y_stride: usize,
    c_stride: usize,
    mb_w: usize,
    mb_h: usize,
    mb_x: usize,
    mb_y: usize,
    mv_x: i32,
    mv_y: i32,
) {
    let mut y_pred = [0_u8; 256];
    mc_luma_plane(
        ref_y,
        y_stride,
        mb_w * 16,
        mb_h * 16,
        (mb_x * 16) as isize,
        (mb_y * 16) as isize,
        16,
        16,
        mv_x,
        mv_y,
        &mut y_pred,
    );
    for r in 0..16_usize {
        let dst_row = (mb_y * 16 + r) * y_stride + mb_x * 16;
        recon_y[dst_row..dst_row + 16].copy_from_slice(&y_pred[r * 16..(r + 1) * 16]);
    }

    let mut c_pred = [0_u8; 64];
    for (ref_c, recon_c) in [(ref_u, recon_u), (ref_v, recon_v)] {
        mc_chroma_plane(
            ref_c,
            c_stride,
            mb_w * 8,
            mb_h * 8,
            (mb_x * 8) as isize,
            (mb_y * 8) as isize,
            8,
            8,
            mv_x,
            mv_y,
            &mut c_pred,
        );
        for r in 0..8_usize {
            let dst_row = (mb_y * 8 + r) * c_stride + mb_x * 8;
            recon_c[dst_row..dst_row + 8].copy_from_slice(&c_pred[r * 8..(r + 1) * 8]);
        }
    }
}

#[allow(
    clippy::too_many_arguments,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::similar_names
)]
fn encode_inter_luma_blocks(
    src_y: &[u8],
    src_stride: usize,
    w: usize,
    h: usize,
    mb_x: usize,
    mb_y: usize,
    qp: u8,
    recon_y: &mut [u8],
    recon_stride: usize,
) -> ([[i32; 16]; 16], u8) {
    let mut out_blocks = [[0_i32; 16]; 16];
    let mut cbp_luma = 0_u8;

    for (blk, out_blk) in out_blocks.iter_mut().enumerate() {
        let bx = ((blk / 4) % 2) * 8 + (blk % 2) * 4;
        let by = (blk / 8) * 8 + ((blk / 2) % 2) * 4;

        let mut res = [0_i32; 16];
        for r in 0..4 {
            let sy = (mb_y * 16 + by + r).min(h - 1);
            let ry = mb_y * 16 + by + r;
            for c in 0..4 {
                let sx = (mb_x * 16 + bx + c).min(w - 1);
                let rx = mb_x * 16 + bx + c;
                res[r * 4 + c] = i32::from(src_y[sy * src_stride + sx])
                    - i32::from(recon_y[ry * recon_stride + rx]);
            }
        }

        let dct = fdct_4x4(&res);
        let q = quant_4x4(&dct, qp, false);
        let mut any_nz = false;
        for i in 0..16 {
            let v = q[ZIGZAG_4X4[i]];
            out_blk[i] = v;
            if v != 0 {
                any_nz = true;
            }
        }
        if any_nz {
            cbp_luma |= 1 << (blk / 4);
            let mut dq = q;
            dequant_4x4(&mut dq, qp, false);
            let mut idct = [0_i32; 16];
            idct_4x4(&dq, &mut idct);
            for r in 0..4 {
                let ry = mb_y * 16 + by + r;
                for c in 0..4 {
                    let rx = mb_x * 16 + bx + c;
                    let idx = ry * recon_stride + rx;
                    recon_y[idx] = (i32::from(recon_y[idx]) + idct[r * 4 + c]).clamp(0, 255) as u8;
                }
            }
        }
    }

    (out_blocks, cbp_luma)
}

#[allow(
    clippy::too_many_arguments,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::similar_names
)]
fn encode_inter_chroma_blocks(
    src_c: &[u8],
    src_stride: usize,
    cw: usize,
    ch: usize,
    mb_x: usize,
    mb_y: usize,
    chroma_qp: u8,
    recon_c: &mut [u8],
    recon_stride: usize,
) -> ([i32; 4], [[i32; 16]; 4], bool, bool) {
    let mut dc_in = [0_i32; 4];
    let mut ac_q = [[0_i32; 16]; 4];
    let mut ac_scan = [[0_i32; 16]; 4];
    let mut has_ac = false;

    for blk in 0..4 {
        let cx = (blk % 2) * 4;
        let cy = (blk / 2) * 4;
        let mut res = [0_i32; 16];
        for r in 0..4 {
            let sy = (mb_y * 8 + cy + r).min(ch - 1);
            let ry = mb_y * 8 + cy + r;
            for c in 0..4 {
                let sx = (mb_x * 8 + cx + c).min(cw - 1);
                let rx = mb_x * 8 + cx + c;
                res[r * 4 + c] = i32::from(src_c[sy * src_stride + sx])
                    - i32::from(recon_c[ry * recon_stride + rx]);
            }
        }
        let dct = fdct_4x4(&res);
        dc_in[blk] = dct[0];
        let q = quant_4x4(&dct, chroma_qp, true);
        ac_q[blk] = q;
        for i in 0..15 {
            let v = q[ZIGZAG_4X4[i + 1]];
            ac_scan[blk][i] = v;
            if v != 0 {
                has_ac = true;
            }
        }
    }

    let dc_h = [
        dc_in[0] + dc_in[1] + dc_in[2] + dc_in[3],
        dc_in[0] - dc_in[1] + dc_in[2] - dc_in[3],
        dc_in[0] + dc_in[1] - dc_in[2] - dc_in[3],
        dc_in[0] - dc_in[1] - dc_in[2] + dc_in[3],
    ];
    let dc_q = quant_2x2_dc(&dc_h, chroma_qp);
    let has_dc = dc_q.iter().any(|&v| v != 0);

    if has_dc || has_ac {
        let mut dc_rec = hadamard_2x2(&dc_q);
        dequant_chroma_dc_scaled(&mut dc_rec, chroma_qp, 16);
        for blk in 0..4 {
            let cx = (blk % 2) * 4;
            let cy = (blk / 2) * 4;
            let mut dq = if has_ac { ac_q[blk] } else { [0_i32; 16] };
            dequant_4x4(&mut dq, chroma_qp, true);
            dq[0] = dc_rec[blk];
            let mut idct = [0_i32; 16];
            idct_4x4(&dq, &mut idct);
            for r in 0..4 {
                let ry = mb_y * 8 + cy + r;
                for c in 0..4 {
                    let rx = mb_x * 8 + cx + c;
                    let idx = ry * recon_stride + rx;
                    recon_c[idx] = (i32::from(recon_c[idx]) + idct[r * 4 + c]).clamp(0, 255) as u8;
                }
            }
        }
    }

    (dc_q, ac_scan, has_dc, has_ac)
}
