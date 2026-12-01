//! H.264 Main Profile CABAC macroblock and residual decoder (ITU-T H.264 §9.3).
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::similar_names
)]

use media_core::{MediaError, Result};
use media_video::VideoFrame;

use crate::h264::cabac::{CabacDecoder, ContextModel};
use crate::h264::cabac_tables::{CABAC_NUM_CONTEXTS, init_cabac_contexts};
use crate::h264::cavlc::ZIGZAG_4X4;
use crate::h264::dpb::DecodedPictureBuffer;
use crate::h264::intra::{
    Intra4x4Mode, Intra4x4Neighbors, Intra16x16Mode, Intra16x16Neighbors, IntraChromaMode,
    predict_intra_4x4, predict_intra_8x8_chroma_with_tl, predict_intra_16x16,
};
use crate::h264::macroblock::{
    CHROMA_4X4_POS, LUMA_4X4_IDX, LUMA_4X4_POS, MacroblockContext, copy_mc_16x16, copy_mc_rect,
    intra4x4_from_u8, parse_chroma_mode, read_4x4_neighbors, read_16x16_neighbors,
    read_chroma_neighbors, resolve_ref_l0, write_chroma_8x8, write_ipcm_mb, write_luma_16x16,
};
use crate::h264::slice::SliceType;
use crate::h264::transform::{
    dequant_4x4, dequant_chroma_dc, hadamard_2x2, hadamard_4x4, idct_4x4,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CabacMbKind {
    I4x4,
    I16x16,
    IPcm,
    PSkip,
    Inter,
}

/// Residual block category (`ctxBlockCat` `0..=4`) per ITU-T H.264 Table 9-42.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResidualCat {
    Intra16x16Dc = 0,
    Intra16x16Ac = 1,
    Luma4x4 = 2,
    ChromaDc = 3,
    ChromaAc = 4,
}

struct CabacMbState {
    mb_w: usize,
    ctxs: [ContextModel; CABAC_NUM_CONTEXTS],
    mb_kind: Vec<CabacMbKind>,
    cbp_luma: Vec<u8>,
    cbp_chroma: Vec<u8>,
    chroma_mode: Vec<u8>,
    prev_qp_delta_nz: bool,
    abs_mvd_x: Vec<[u16; 16]>,
    abs_mvd_y: Vec<[u16; 16]>,
    cbf_luma_dc: Vec<bool>,
    cbf_luma: Vec<[bool; 16]>,
    cbf_chroma_dc: Vec<[bool; 2]>,
    cbf_chroma_ac: Vec<[[bool; 4]; 2]>,
}

impl CabacMbState {
    fn new(
        mb_w: usize,
        total_mbs: usize,
        slice_type: SliceType,
        cabac_init_idc: u8,
        slice_qp: i32,
    ) -> Self {
        Self {
            mb_w,
            ctxs: init_cabac_contexts(slice_type, cabac_init_idc, slice_qp),
            mb_kind: vec![CabacMbKind::PSkip; total_mbs],
            cbp_luma: vec![0; total_mbs],
            cbp_chroma: vec![0; total_mbs],
            chroma_mode: vec![0; total_mbs],
            prev_qp_delta_nz: false,
            abs_mvd_x: vec![[0; 16]; total_mbs],
            abs_mvd_y: vec![[0; 16]; total_mbs],
            cbf_luma_dc: vec![false; total_mbs],
            cbf_luma: vec![[false; 16]; total_mbs],
            cbf_chroma_dc: vec![[false; 2]; total_mbs],
            cbf_chroma_ac: vec![[[false; 4]; 2]; total_mbs],
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn set_rect_mvd(
        &mut self,
        mb_idx: usize,
        bx: usize,
        by: usize,
        bw4: usize,
        bh4: usize,
        mx: u16,
        my: u16,
    ) {
        for dy in 0..bh4 {
            for dx in 0..bw4 {
                let blk = LUMA_4X4_IDX[by + dy][bx + dx];
                self.abs_mvd_x[mb_idx][blk] = mx;
                self.abs_mvd_y[mb_idx][blk] = my;
            }
        }
    }

    fn left_mb(&self, mb_x: usize, mb_y: usize) -> Option<usize> {
        (mb_x > 0).then(|| mb_y * self.mb_w + (mb_x - 1))
    }

    fn top_mb(&self, mb_x: usize, mb_y: usize) -> Option<usize> {
        (mb_y > 0).then(|| (mb_y - 1) * self.mb_w + mb_x)
    }

    fn neighbor_mvd(&self, x4: isize, y4: isize, comp: usize) -> u16 {
        if x4 < 0 || y4 < 0 || x4 >= (self.mb_w * 4) as isize {
            return 0;
        }
        let ux = x4 as usize;
        let uy = y4 as usize;
        let mb_idx = (uy / 4) * self.mb_w + (ux / 4);
        let blk = LUMA_4X4_IDX[uy % 4][ux % 4];
        if comp == 0 {
            self.abs_mvd_x[mb_idx][blk]
        } else {
            self.abs_mvd_y[mb_idx][blk]
        }
    }

    fn mark_ipcm(
        &mut self,
        mb_idx: usize,
        frame: &mut VideoFrame,
        mb_ctx: &mut MacroblockContext,
        mb_x: usize,
        mb_y: usize,
        raw: &[u8],
    ) {
        write_ipcm_mb(frame, mb_x, mb_y, raw);
        self.mb_kind[mb_idx] = CabacMbKind::IPcm;
        self.cbp_luma[mb_idx] = 15;
        self.cbp_chroma[mb_idx] = 2;
        self.chroma_mode[mb_idx] = 0;
        self.prev_qp_delta_nz = false;
        self.abs_mvd_x[mb_idx].fill(0);
        self.abs_mvd_y[mb_idx].fill(0);
        self.cbf_luma_dc[mb_idx] = true;
        self.cbf_luma[mb_idx].fill(true);
        self.cbf_chroma_dc[mb_idx].fill(true);
        self.cbf_chroma_ac[mb_idx] = [[true; 4]; 2];
        mb_ctx.mb_is_intra[mb_idx] = true;
        mb_ctx.intra4x4_modes[mb_idx].fill(Intra4x4Mode::Dc);
        mb_ctx.set_rect_mv(mb_x, mb_y, 0, 0, 4, 4, (0, 0), -1);
    }

    fn mark_pskip(&mut self, mb_idx: usize) {
        self.mb_kind[mb_idx] = CabacMbKind::PSkip;
        self.cbp_luma[mb_idx] = 0;
        self.cbp_chroma[mb_idx] = 0;
        self.chroma_mode[mb_idx] = 0;
        self.prev_qp_delta_nz = false;
        self.abs_mvd_x[mb_idx].fill(0);
        self.abs_mvd_y[mb_idx].fill(0);
        self.cbf_luma_dc[mb_idx] = false;
        self.cbf_luma[mb_idx].fill(false);
        self.cbf_chroma_dc[mb_idx].fill(false);
        self.cbf_chroma_ac[mb_idx] = [[false; 4]; 2];
    }
}

/// Decodes a CABAC I-slice (`I_4x4`, `I_16x16`, `I_PCM`) into `frame`.
pub fn decode_cabac_i_slice(
    cabac: &mut CabacDecoder<'_>,
    frame: &mut VideoFrame,
    mb_ctx: &mut MacroblockContext,
    total_mbs: usize,
) -> Result<()> {
    let mut st = CabacMbState::new(mb_ctx.mb_w, total_mbs, SliceType::I, 0, mb_ctx.qp);
    for mb_idx in 0..total_mbs {
        let mb_x = mb_idx % mb_ctx.mb_w;
        let mb_y = mb_idx / mb_ctx.mb_w;
        let mb_type = decode_i_slice_mb_type(cabac, &mut st, mb_x, mb_y)?;
        decode_cabac_intra_mb(cabac, &mut st, frame, mb_ctx, mb_idx, mb_x, mb_y, mb_type)?;
        let eos = cabac.decode_terminate()?;
        if eos == 1 {
            break;
        }
    }
    Ok(())
}

/// Decodes a CABAC P-slice (`P_Skip`, `P_L0_*`, `P_8x8`, Intra-in-P) into `frame`.
#[allow(clippy::too_many_arguments)]
pub fn decode_cabac_p_slice(
    cabac: &mut CabacDecoder<'_>,
    frame: &mut VideoFrame,
    dpb: &DecodedPictureBuffer,
    num_ref_idx_l0_active_minus1: u32,
    cabac_init_idc: u8,
    mb_ctx: &mut MacroblockContext,
    total_mbs: usize,
) -> Result<()> {
    let mut st = CabacMbState::new(
        mb_ctx.mb_w,
        total_mbs,
        SliceType::P,
        cabac_init_idc,
        mb_ctx.qp,
    );
    for mb_idx in 0..total_mbs {
        let mb_x = mb_idx % mb_ctx.mb_w;
        let mb_y = mb_idx / mb_ctx.mb_w;
        if decode_mb_skip_flag(cabac, &mut st, mb_x, mb_y)? {
            let (mv_x, mv_y) = mb_ctx.predict_mv_pskip(mb_x, mb_y);
            mb_ctx.set_rect_mv(mb_x, mb_y, 0, 0, 4, 4, (mv_x, mv_y), 0);
            mb_ctx.mb_is_intra[mb_idx] = false;
            mb_ctx.mb_qps[mb_idx] = mb_ctx.qp as u8;
            st.mark_pskip(mb_idx);
            let ref_l0 = resolve_ref_l0(dpb, 0)?;
            copy_mc_16x16(ref_l0, frame, mb_x, mb_y, mv_x, mv_y);
        } else {
            let b0 = cabac.decode_decision(&mut st.ctxs[14])?;
            if b0 == 0 {
                decode_cabac_inter_mb(
                    cabac,
                    &mut st,
                    frame,
                    dpb,
                    num_ref_idx_l0_active_minus1,
                    mb_ctx,
                    mb_idx,
                    mb_x,
                    mb_y,
                )?;
            } else {
                let intra_type = decode_p_intra_mb_type(cabac, &mut st)?;
                decode_cabac_intra_mb(
                    cabac, &mut st, frame, mb_ctx, mb_idx, mb_x, mb_y, intra_type,
                )?;
            }
        }
        let eos = cabac.decode_terminate()?;
        if eos == 1 {
            break;
        }
    }
    Ok(())
}

fn decode_mb_skip_flag(
    cabac: &mut CabacDecoder<'_>,
    st: &mut CabacMbState,
    mb_x: usize,
    mb_y: usize,
) -> Result<bool> {
    let a = st
        .left_mb(mb_x, mb_y)
        .map_or(0, |idx| usize::from(st.mb_kind[idx] != CabacMbKind::PSkip));
    let b = st
        .top_mb(mb_x, mb_y)
        .map_or(0, |idx| usize::from(st.mb_kind[idx] != CabacMbKind::PSkip));
    Ok(cabac.decode_decision(&mut st.ctxs[11 + a + b])? != 0)
}

fn decode_i_slice_mb_type(
    cabac: &mut CabacDecoder<'_>,
    st: &mut CabacMbState,
    mb_x: usize,
    mb_y: usize,
) -> Result<u32> {
    let a = st
        .left_mb(mb_x, mb_y)
        .map_or(0, |idx| usize::from(st.mb_kind[idx] != CabacMbKind::I4x4));
    let b = st
        .top_mb(mb_x, mb_y)
        .map_or(0, |idx| usize::from(st.mb_kind[idx] != CabacMbKind::I4x4));
    if cabac.decode_decision(&mut st.ctxs[3 + a + b])? == 0 {
        return Ok(0);
    }
    if cabac.decode_terminate()? == 1 {
        return Ok(25);
    }
    let cbp_luma = u32::from(cabac.decode_decision(&mut st.ctxs[6])?) * 12;
    let cbp_chroma = if cabac.decode_decision(&mut st.ctxs[7])? == 0 {
        0
    } else if cabac.decode_decision(&mut st.ctxs[8])? == 0 {
        1
    } else {
        2
    };
    let pred_b0 = u32::from(cabac.decode_decision(&mut st.ctxs[9])?);
    let pred_b1 = u32::from(cabac.decode_decision(&mut st.ctxs[10])?);
    let pred = (pred_b0 << 1) | pred_b1;
    Ok(1 + cbp_luma + cbp_chroma * 4 + pred)
}

fn decode_p_intra_mb_type(cabac: &mut CabacDecoder<'_>, st: &mut CabacMbState) -> Result<u32> {
    if cabac.decode_decision(&mut st.ctxs[17])? == 0 {
        return Ok(0);
    }
    if cabac.decode_terminate()? == 1 {
        return Ok(25);
    }
    let cbp_luma = u32::from(cabac.decode_decision(&mut st.ctxs[18])?) * 12;
    let cbp_chroma = if cabac.decode_decision(&mut st.ctxs[19])? == 0 {
        0
    } else {
        1 + u32::from(cabac.decode_decision(&mut st.ctxs[19])?)
    };
    let pred_b0 = u32::from(cabac.decode_decision(&mut st.ctxs[20])?);
    let pred_b1 = u32::from(cabac.decode_decision(&mut st.ctxs[20])?);
    let pred = (pred_b0 << 1) | pred_b1;
    Ok(1 + cbp_luma + cbp_chroma * 4 + pred)
}

#[allow(clippy::too_many_arguments)]
fn decode_cabac_intra_mb(
    cabac: &mut CabacDecoder<'_>,
    st: &mut CabacMbState,
    frame: &mut VideoFrame,
    mb_ctx: &mut MacroblockContext,
    mb_idx: usize,
    mb_x: usize,
    mb_y: usize,
    mb_type: u32,
) -> Result<()> {
    mb_ctx.mb_is_intra[mb_idx] = true;
    mb_ctx.set_rect_mv(mb_x, mb_y, 0, 0, 4, 4, (0, 0), -1);
    st.abs_mvd_x[mb_idx].fill(0);
    st.abs_mvd_y[mb_idx].fill(0);

    match mb_type {
        0 => decode_cabac_i4x4(cabac, st, frame, mb_ctx, mb_idx, mb_x, mb_y),
        1..=24 => decode_cabac_i16x16(cabac, st, frame, mb_ctx, mb_idx, mb_x, mb_y, mb_type),
        25 => {
            let raw = cabac.read_ipcm_and_reinit(384)?;
            st.mark_ipcm(mb_idx, frame, mb_ctx, mb_x, mb_y, raw);
            mb_ctx.mb_qps[mb_idx] = mb_ctx.qp as u8;
            Ok(())
        }
        other => Err(MediaError::InvalidData(format!(
            "invalid CABAC intra mb_type {other}"
        ))),
    }
}

fn decode_cabac_i4x4(
    cabac: &mut CabacDecoder<'_>,
    st: &mut CabacMbState,
    frame: &mut VideoFrame,
    mb_ctx: &mut MacroblockContext,
    mb_idx: usize,
    mb_x: usize,
    mb_y: usize,
) -> Result<()> {
    st.mb_kind[mb_idx] = CabacMbKind::I4x4;
    let mut modes = [Intra4x4Mode::Dc; 16];
    for (blk_idx, slot) in modes.iter_mut().enumerate() {
        let mpm = mb_ctx.predicted_intra4x4_mode(mb_x, mb_y, blk_idx);
        let mode = if cabac.decode_decision(&mut st.ctxs[68])? != 0 {
            mpm
        } else {
            let b0 = cabac.decode_decision(&mut st.ctxs[69])?;
            let b1 = cabac.decode_decision(&mut st.ctxs[69])?;
            let b2 = cabac.decode_decision(&mut st.ctxs[69])?;
            let rem = b0 | (b1 << 1) | (b2 << 2);
            let raw = if rem < (mpm as u8) { rem } else { rem + 1 };
            intra4x4_from_u8(raw)
        };
        *slot = mode;
        mb_ctx.intra4x4_modes[mb_idx][blk_idx] = mode;
    }

    let chroma_mode_u8 = decode_intra_chroma_pred_mode(cabac, st, mb_x, mb_y)?;
    st.chroma_mode[mb_idx] = chroma_mode_u8;
    let chroma_mode = parse_chroma_mode(u32::from(chroma_mode_u8))?;

    let (cbp_luma, cbp_chroma) = decode_cbp(cabac, st, mb_x, mb_y)?;
    st.cbp_luma[mb_idx] = cbp_luma;
    st.cbp_chroma[mb_idx] = cbp_chroma;

    if cbp_luma != 0 || cbp_chroma != 0 {
        decode_mb_qp_delta(cabac, st, mb_ctx)?;
    } else {
        st.prev_qp_delta_nz = false;
    }
    let qp = mb_ctx.qp as u8;
    mb_ctx.mb_qps[mb_idx] = qp;

    for (blk_idx, &mode) in modes.iter().enumerate() {
        let (bx_px, by_px) = LUMA_4X4_POS[blk_idx];
        let x0 = mb_x * 16 + bx_px;
        let y0 = mb_y * 16 + by_px;
        let (top_buf, tr_buf, left_buf, tl) = read_4x4_neighbors(frame, x0, y0, blk_idx);
        let mut pred = [0_u8; 16];
        predict_intra_4x4(
            mode,
            &Intra4x4Neighbors {
                top: top_buf.as_ref(),
                top_right: tr_buf.as_ref(),
                left: left_buf.as_ref(),
                top_left: tl,
            },
            &mut pred,
        );

        let i8x8 = blk_idx / 4;
        let mut res = [0_i32; 16];
        if (cbp_luma & (1 << i8x8)) != 0 {
            let mut coeffs = [0_i32; 16];
            let cbf_inc = luma_cbf_inc(st, mb_x, mb_y, blk_idx, true, false);
            let nz = decode_residual_block(cabac, st, ResidualCat::Luma4x4, cbf_inc, &mut coeffs)?;
            st.cbf_luma[mb_idx][blk_idx] = nz;
            if nz {
                dequant_4x4(&mut coeffs, qp, false);
                idct_4x4(&coeffs, &mut res);
            }
        }

        let y_plane = &mut frame.buffer.planes_mut()[0];
        let stride = y_plane.stride();
        let data = y_plane.data_mut();
        for r in 0..4 {
            for c in 0..4 {
                let val = i32::from(pred[r * 4 + c]) + res[r * 4 + c];
                data[(y0 + r) * stride + (x0 + c)] = val.clamp(0, 255) as u8;
            }
        }
    }

    decode_cabac_intra_chroma(
        cabac,
        st,
        frame,
        mb_ctx,
        mb_idx,
        mb_x,
        mb_y,
        cbp_chroma,
        chroma_mode,
        qp,
    )
}

#[allow(clippy::too_many_arguments)]
fn decode_cabac_i16x16(
    cabac: &mut CabacDecoder<'_>,
    st: &mut CabacMbState,
    frame: &mut VideoFrame,
    mb_ctx: &mut MacroblockContext,
    mb_idx: usize,
    mb_x: usize,
    mb_y: usize,
    mb_type: u32,
) -> Result<()> {
    st.mb_kind[mb_idx] = CabacMbKind::I16x16;
    mb_ctx.intra4x4_modes[mb_idx].fill(Intra4x4Mode::Dc);
    let offset = mb_type - 1;
    let luma_mode = match offset % 4 {
        0 => Intra16x16Mode::Vertical,
        1 => Intra16x16Mode::Horizontal,
        2 => Intra16x16Mode::Dc,
        _ => Intra16x16Mode::Plane,
    };
    let cbp_chroma = ((offset / 4) % 3) as u8;
    let cbp_luma = if offset >= 12 { 15_u8 } else { 0_u8 };
    st.cbp_luma[mb_idx] = cbp_luma;
    st.cbp_chroma[mb_idx] = cbp_chroma;

    let chroma_mode_u8 = decode_intra_chroma_pred_mode(cabac, st, mb_x, mb_y)?;
    st.chroma_mode[mb_idx] = chroma_mode_u8;
    let chroma_mode = parse_chroma_mode(u32::from(chroma_mode_u8))?;

    decode_mb_qp_delta(cabac, st, mb_ctx)?;
    let qp = mb_ctx.qp as u8;
    mb_ctx.mb_qps[mb_idx] = qp;

    let mut dc_coeffs = [0_i32; 16];
    let dc_inc = luma_dc_cbf_inc(st, mb_x, mb_y);
    let dc_nz =
        decode_residual_block(cabac, st, ResidualCat::Intra16x16Dc, dc_inc, &mut dc_coeffs)?;
    st.cbf_luma_dc[mb_idx] = dc_nz;
    let mut dc_transformed = hadamard_4x4(&dc_coeffs);
    for val in &mut dc_transformed {
        *val >>= 2;
    }
    dequant_4x4(&mut dc_transformed, qp, false);

    let mut pred_y = [0_u8; 256];
    let (top_buf, left_buf, tl) = read_16x16_neighbors(frame, mb_x, mb_y);
    predict_intra_16x16(
        luma_mode,
        &Intra16x16Neighbors {
            top: top_buf.as_ref(),
            left: left_buf.as_ref(),
            top_left: tl,
        },
        &mut pred_y,
    );

    let mut recon_y = pred_y;
    for blk_idx in 0..16 {
        let mut ac = [0_i32; 16];
        if cbp_luma != 0 {
            let ac_inc = luma_cbf_inc(st, mb_x, mb_y, blk_idx, true, true);
            let ac_nz =
                decode_residual_block(cabac, st, ResidualCat::Intra16x16Ac, ac_inc, &mut ac)?;
            st.cbf_luma[mb_idx][blk_idx] = ac_nz;
            if ac_nz {
                dequant_4x4(&mut ac, qp, true);
            }
        }
        ac[0] = dc_transformed[blk_idx];
        let mut res = [0_i32; 16];
        idct_4x4(&ac, &mut res);

        let (bx_px, by_px) = LUMA_4X4_POS[blk_idx];
        for r in 0..4 {
            for c in 0..4 {
                let idx = (by_px + r) * 16 + (bx_px + c);
                let val = i32::from(recon_y[idx]) + res[r * 4 + c];
                recon_y[idx] = val.clamp(0, 255) as u8;
            }
        }
    }
    write_luma_16x16(frame, mb_x, mb_y, &recon_y);

    decode_cabac_intra_chroma(
        cabac,
        st,
        frame,
        mb_ctx,
        mb_idx,
        mb_x,
        mb_y,
        cbp_chroma,
        chroma_mode,
        qp,
    )
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn decode_cabac_inter_mb(
    cabac: &mut CabacDecoder<'_>,
    st: &mut CabacMbState,
    frame: &mut VideoFrame,
    dpb: &DecodedPictureBuffer,
    num_ref_idx_l0_active_minus1: u32,
    mb_ctx: &mut MacroblockContext,
    mb_idx: usize,
    mb_x: usize,
    mb_y: usize,
) -> Result<()> {
    st.mb_kind[mb_idx] = CabacMbKind::Inter;
    mb_ctx.mb_is_intra[mb_idx] = false;
    mb_ctx.intra4x4_modes[mb_idx].fill(Intra4x4Mode::Dc);

    let b1 = cabac.decode_decision(&mut st.ctxs[15])?;
    let p_type = if b1 == 0 {
        if cabac.decode_decision(&mut st.ctxs[16])? == 0 {
            0 // P_L0_16x16
        } else {
            3 // P_8x8
        }
    } else if cabac.decode_decision(&mut st.ctxs[17])? == 0 {
        2 // P_L0_L0_8x16
    } else {
        1 // P_L0_L0_16x8
    };

    match p_type {
        0 => {
            let ref_idx = decode_ref_idx(
                cabac,
                st,
                mb_ctx,
                num_ref_idx_l0_active_minus1,
                mb_x,
                mb_y,
                0,
                0,
            )?;
            let ref_l0 = resolve_ref_l0(dpb, ref_idx)?;
            let (mvp_x, mvp_y) = mb_ctx.predict_mv_4x4(mb_x, mb_y, 0, 0, 4, ref_idx as i8);
            let (dx, ax) = decode_mvd(cabac, st, mb_x, mb_y, 0, 0, 0)?;
            let (dy, ay) = decode_mvd(cabac, st, mb_x, mb_y, 0, 0, 1)?;
            let mv_x = mvp_x + dx;
            let mv_y = mvp_y + dy;
            mb_ctx.set_rect_mv(mb_x, mb_y, 0, 0, 4, 4, (mv_x, mv_y), ref_idx as i8);
            st.set_rect_mvd(mb_idx, 0, 0, 4, 4, ax, ay);
            copy_mc_rect(ref_l0, frame, mb_x * 16, mb_y * 16, 16, 16, mv_x, mv_y);
        }
        1 => {
            let ref0 = decode_ref_idx(
                cabac,
                st,
                mb_ctx,
                num_ref_idx_l0_active_minus1,
                mb_x,
                mb_y,
                0,
                0,
            )?;
            mb_ctx.set_rect_mv(mb_x, mb_y, 0, 0, 4, 2, (0, 0), ref0 as i8);
            let ref1 = decode_ref_idx(
                cabac,
                st,
                mb_ctx,
                num_ref_idx_l0_active_minus1,
                mb_x,
                mb_y,
                0,
                2,
            )?;
            let r0_frame = resolve_ref_l0(dpb, ref0)?;
            let r1_frame = resolve_ref_l0(dpb, ref1)?;

            let (mvp0_x, mvp0_y) = mb_ctx.predict_mv_16x8(mb_x, mb_y, 0, ref0 as i8);
            let (dx0, ax0) = decode_mvd(cabac, st, mb_x, mb_y, 0, 0, 0)?;
            let (dy0, ay0) = decode_mvd(cabac, st, mb_x, mb_y, 0, 0, 1)?;
            let mv0 = (mvp0_x + dx0, mvp0_y + dy0);
            mb_ctx.set_rect_mv(mb_x, mb_y, 0, 0, 4, 2, mv0, ref0 as i8);
            st.set_rect_mvd(mb_idx, 0, 0, 4, 2, ax0, ay0);

            let (mvp1_x, mvp1_y) = mb_ctx.predict_mv_16x8(mb_x, mb_y, 1, ref1 as i8);
            let (dx1, ax1) = decode_mvd(cabac, st, mb_x, mb_y, 0, 2, 0)?;
            let (dy1, ay1) = decode_mvd(cabac, st, mb_x, mb_y, 0, 2, 1)?;
            let mv1 = (mvp1_x + dx1, mvp1_y + dy1);
            mb_ctx.set_rect_mv(mb_x, mb_y, 0, 2, 4, 2, mv1, ref1 as i8);
            st.set_rect_mvd(mb_idx, 0, 2, 4, 2, ax1, ay1);

            copy_mc_rect(r0_frame, frame, mb_x * 16, mb_y * 16, 16, 8, mv0.0, mv0.1);
            copy_mc_rect(
                r1_frame,
                frame,
                mb_x * 16,
                mb_y * 16 + 8,
                16,
                8,
                mv1.0,
                mv1.1,
            );
        }
        2 => {
            let ref0 = decode_ref_idx(
                cabac,
                st,
                mb_ctx,
                num_ref_idx_l0_active_minus1,
                mb_x,
                mb_y,
                0,
                0,
            )?;
            mb_ctx.set_rect_mv(mb_x, mb_y, 0, 0, 2, 4, (0, 0), ref0 as i8);
            let ref1 = decode_ref_idx(
                cabac,
                st,
                mb_ctx,
                num_ref_idx_l0_active_minus1,
                mb_x,
                mb_y,
                2,
                0,
            )?;
            let r0_frame = resolve_ref_l0(dpb, ref0)?;
            let r1_frame = resolve_ref_l0(dpb, ref1)?;

            let (mvp0_x, mvp0_y) = mb_ctx.predict_mv_8x16(mb_x, mb_y, 0, ref0 as i8);
            let (dx0, ax0) = decode_mvd(cabac, st, mb_x, mb_y, 0, 0, 0)?;
            let (dy0, ay0) = decode_mvd(cabac, st, mb_x, mb_y, 0, 0, 1)?;
            let mv0 = (mvp0_x + dx0, mvp0_y + dy0);
            mb_ctx.set_rect_mv(mb_x, mb_y, 0, 0, 2, 4, mv0, ref0 as i8);
            st.set_rect_mvd(mb_idx, 0, 0, 2, 4, ax0, ay0);

            let (mvp1_x, mvp1_y) = mb_ctx.predict_mv_8x16(mb_x, mb_y, 1, ref1 as i8);
            let (dx1, ax1) = decode_mvd(cabac, st, mb_x, mb_y, 2, 0, 0)?;
            let (dy1, ay1) = decode_mvd(cabac, st, mb_x, mb_y, 2, 0, 1)?;
            let mv1 = (mvp1_x + dx1, mvp1_y + dy1);
            mb_ctx.set_rect_mv(mb_x, mb_y, 2, 0, 2, 4, mv1, ref1 as i8);
            st.set_rect_mvd(mb_idx, 2, 0, 2, 4, ax1, ay1);

            copy_mc_rect(r0_frame, frame, mb_x * 16, mb_y * 16, 8, 16, mv0.0, mv0.1);
            copy_mc_rect(
                r1_frame,
                frame,
                mb_x * 16 + 8,
                mb_y * 16,
                8,
                16,
                mv1.0,
                mv1.1,
            );
        }
        _ => {
            decode_cabac_p8x8(
                cabac,
                st,
                dpb,
                num_ref_idx_l0_active_minus1,
                frame,
                mb_ctx,
                mb_idx,
                mb_x,
                mb_y,
            )?;
        }
    }

    let (cbp_luma, cbp_chroma) = decode_cbp(cabac, st, mb_x, mb_y)?;
    st.cbp_luma[mb_idx] = cbp_luma;
    st.cbp_chroma[mb_idx] = cbp_chroma;
    if cbp_luma != 0 || cbp_chroma != 0 {
        decode_mb_qp_delta(cabac, st, mb_ctx)?;
    } else {
        st.prev_qp_delta_nz = false;
    }
    let qp = mb_ctx.qp as u8;
    mb_ctx.mb_qps[mb_idx] = qp;

    for (blk_idx, &(bx_px, by_px)) in LUMA_4X4_POS.iter().enumerate() {
        let i8x8 = blk_idx / 4;
        if (cbp_luma & (1 << i8x8)) == 0 {
            continue;
        }
        let mut coeffs = [0_i32; 16];
        let cbf_inc = luma_cbf_inc(st, mb_x, mb_y, blk_idx, false, false);
        let nz = decode_residual_block(cabac, st, ResidualCat::Luma4x4, cbf_inc, &mut coeffs)?;
        st.cbf_luma[mb_idx][blk_idx] = nz;
        if nz {
            dequant_4x4(&mut coeffs, qp, false);
            let mut res = [0_i32; 16];
            idct_4x4(&coeffs, &mut res);
            let y_plane = &mut frame.buffer.planes_mut()[0];
            let stride = y_plane.stride();
            let data = y_plane.data_mut();
            for r in 0..4 {
                for c in 0..4 {
                    let idx = (mb_y * 16 + by_px + r) * stride + (mb_x * 16 + bx_px + c);
                    data[idx] = (i32::from(data[idx]) + res[r * 4 + c]).clamp(0, 255) as u8;
                }
            }
        }
    }

    if cbp_chroma != 0 {
        decode_cabac_inter_chroma(cabac, st, frame, mb_ctx, mb_idx, mb_x, mb_y, cbp_chroma, qp)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn decode_cabac_p8x8(
    cabac: &mut CabacDecoder<'_>,
    st: &mut CabacMbState,
    dpb: &DecodedPictureBuffer,
    num_ref_idx_l0_active_minus1: u32,
    frame: &mut VideoFrame,
    mb_ctx: &mut MacroblockContext,
    mb_idx: usize,
    mb_x: usize,
    mb_y: usize,
) -> Result<()> {
    let mut sub_types = [0_u8; 4];
    for slot in &mut sub_types {
        *slot = if cabac.decode_decision(&mut st.ctxs[21])? != 0 {
            0 // P_L0_8x8
        } else if cabac.decode_decision(&mut st.ctxs[22])? == 0 {
            1 // P_L0_8x4
        } else if cabac.decode_decision(&mut st.ctxs[23])? != 0 {
            2 // P_L0_4x8
        } else {
            3 // P_L0_4x4
        };
    }

    let mut ref_idxs = [0_u32; 4];
    if num_ref_idx_l0_active_minus1 > 0 {
        for (sub_idx, slot) in ref_idxs.iter_mut().enumerate() {
            let bx = (sub_idx % 2) * 2;
            let by = (sub_idx / 2) * 2;
            let r = decode_ref_idx(
                cabac,
                st,
                mb_ctx,
                num_ref_idx_l0_active_minus1,
                mb_x,
                mb_y,
                bx,
                by,
            )?;
            *slot = r;
            mb_ctx.set_rect_mv(mb_x, mb_y, bx, by, 2, 2, (0, 0), r as i8);
        }
    }

    for (sub_idx, &sub_t) in sub_types.iter().enumerate() {
        let ref_idx = ref_idxs[sub_idx];
        let ref_i8 = ref_idx as i8;
        let ref_l0 = resolve_ref_l0(dpb, ref_idx)?;
        let bx = (sub_idx % 2) * 2;
        let by = (sub_idx / 2) * 2;
        let sx = mb_x * 16 + bx * 4;
        let sy = mb_y * 16 + by * 4;
        match sub_t {
            0 => {
                let (mvp_x, mvp_y) = mb_ctx.predict_mv_4x4(mb_x, mb_y, bx, by, 2, ref_i8);
                let (dx, ax) = decode_mvd(cabac, st, mb_x, mb_y, bx, by, 0)?;
                let (dy, ay) = decode_mvd(cabac, st, mb_x, mb_y, bx, by, 1)?;
                let mv = (mvp_x + dx, mvp_y + dy);
                mb_ctx.set_rect_mv(mb_x, mb_y, bx, by, 2, 2, mv, ref_i8);
                st.set_rect_mvd(mb_idx, bx, by, 2, 2, ax, ay);
                copy_mc_rect(ref_l0, frame, sx, sy, 8, 8, mv.0, mv.1);
            }
            1 => {
                for (p, dy_px) in [0, 4].into_iter().enumerate() {
                    let (mvp_x, mvp_y) = mb_ctx.predict_mv_4x4(mb_x, mb_y, bx, by + p, 2, ref_i8);
                    let (dx, ax) = decode_mvd(cabac, st, mb_x, mb_y, bx, by + p, 0)?;
                    let (dy, ay) = decode_mvd(cabac, st, mb_x, mb_y, bx, by + p, 1)?;
                    let mv = (mvp_x + dx, mvp_y + dy);
                    mb_ctx.set_rect_mv(mb_x, mb_y, bx, by + p, 2, 1, mv, ref_i8);
                    st.set_rect_mvd(mb_idx, bx, by + p, 2, 1, ax, ay);
                    copy_mc_rect(ref_l0, frame, sx, sy + dy_px, 8, 4, mv.0, mv.1);
                }
            }
            2 => {
                for (p, dx_px) in [0, 4].into_iter().enumerate() {
                    let (mvp_x, mvp_y) = mb_ctx.predict_mv_4x4(mb_x, mb_y, bx + p, by, 1, ref_i8);
                    let (dx, ax) = decode_mvd(cabac, st, mb_x, mb_y, bx + p, by, 0)?;
                    let (dy, ay) = decode_mvd(cabac, st, mb_x, mb_y, bx + p, by, 1)?;
                    let mv = (mvp_x + dx, mvp_y + dy);
                    mb_ctx.set_rect_mv(mb_x, mb_y, bx + p, by, 1, 2, mv, ref_i8);
                    st.set_rect_mvd(mb_idx, bx + p, by, 1, 2, ax, ay);
                    copy_mc_rect(ref_l0, frame, sx + dx_px, sy, 4, 8, mv.0, mv.1);
                }
            }
            _ => {
                for (py, dy_px) in [0, 4].into_iter().enumerate() {
                    for (px, dx_px) in [0, 4].into_iter().enumerate() {
                        let (mvp_x, mvp_y) =
                            mb_ctx.predict_mv_4x4(mb_x, mb_y, bx + px, by + py, 1, ref_i8);
                        let (dx, ax) = decode_mvd(cabac, st, mb_x, mb_y, bx + px, by + py, 0)?;
                        let (dy, ay) = decode_mvd(cabac, st, mb_x, mb_y, bx + px, by + py, 1)?;
                        let mv = (mvp_x + dx, mvp_y + dy);
                        mb_ctx.set_rect_mv(mb_x, mb_y, bx + px, by + py, 1, 1, mv, ref_i8);
                        st.set_rect_mvd(mb_idx, bx + px, by + py, 1, 1, ax, ay);
                        copy_mc_rect(ref_l0, frame, sx + dx_px, sy + dy_px, 4, 4, mv.0, mv.1);
                    }
                }
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn decode_ref_idx(
    cabac: &mut CabacDecoder<'_>,
    st: &mut CabacMbState,
    mb_ctx: &MacroblockContext,
    num_ref_idx_l0_active_minus1: u32,
    mb_x: usize,
    mb_y: usize,
    bx: usize,
    by: usize,
) -> Result<u32> {
    if num_ref_idx_l0_active_minus1 == 0 {
        return Ok(0);
    }
    let x4 = (mb_x * 4 + bx) as isize;
    let y4 = (mb_y * 4 + by) as isize;
    let a = mb_ctx
        .ref_at_4x4(x4 - 1, y4)
        .map_or(0, |r| usize::from(r > 0));
    let b = mb_ctx
        .ref_at_4x4(x4, y4 - 1)
        .map_or(0, |r| usize::from(r > 0));
    if cabac.decode_decision(&mut st.ctxs[54 + a + 2 * b])? == 0 {
        return Ok(0);
    }
    let mut val = 1_u32;
    if cabac.decode_decision(&mut st.ctxs[58])? == 0 {
        return Ok(val);
    }
    val += 1;
    while cabac.decode_decision(&mut st.ctxs[59])? != 0 {
        val += 1;
        if val > 32 {
            return Err(MediaError::InvalidData(
                "CABAC ref_idx_l0 overflow".to_owned(),
            ));
        }
    }
    Ok(val)
}

fn decode_mvd(
    cabac: &mut CabacDecoder<'_>,
    st: &mut CabacMbState,
    mb_x: usize,
    mb_y: usize,
    bx: usize,
    by: usize,
    comp: usize,
) -> Result<(i32, u16)> {
    let x4 = (mb_x * 4 + bx) as isize;
    let y4 = (mb_y * 4 + by) as isize;
    let sum = st.neighbor_mvd(x4 - 1, y4, comp) + st.neighbor_mvd(x4, y4 - 1, comp);
    let inc0 = if sum < 3 {
        0
    } else if sum <= 32 {
        1
    } else {
        2
    };
    let base = if comp == 0 { 40 } else { 47 };
    if cabac.decode_decision(&mut st.ctxs[base + inc0])? == 0 {
        return Ok((0, 0));
    }

    let mut abs_val = 1_u32;
    for bin_idx in 1..9_usize {
        let inc = match bin_idx {
            1 => 3,
            2 => 4,
            3 => 5,
            _ => 6,
        };
        if cabac.decode_decision(&mut st.ctxs[base + inc])? == 0 {
            break;
        }
        abs_val += 1;
    }
    if abs_val == 9 {
        abs_val += cabac.decode_egk_bypass(3)?;
    }

    let sign = cabac.decode_bypass()?;
    let signed = if sign != 0 {
        -(abs_val as i32)
    } else {
        abs_val as i32
    };
    let clamped = abs_val.min(255) as u16;
    Ok((signed, clamped))
}

fn decode_mb_qp_delta(
    cabac: &mut CabacDecoder<'_>,
    st: &mut CabacMbState,
    mb_ctx: &mut MacroblockContext,
) -> Result<()> {
    let c0 = 60 + usize::from(st.prev_qp_delta_nz);
    if cabac.decode_decision(&mut st.ctxs[c0])? == 0 {
        st.prev_qp_delta_nz = false;
        return Ok(());
    }
    let mut k = 1_u32;
    if cabac.decode_decision(&mut st.ctxs[62])? != 0 {
        k += 1;
        while cabac.decode_decision(&mut st.ctxs[63])? != 0 {
            k += 1;
            if k > 128 {
                return Err(MediaError::InvalidData(
                    "CABAC mb_qp_delta overflow".to_owned(),
                ));
            }
        }
    }
    let delta = if k % 2 == 1 {
        k.div_ceil(2) as i32
    } else {
        -((k / 2) as i32)
    };
    st.prev_qp_delta_nz = delta != 0;
    mb_ctx.qp = (mb_ctx.qp + delta).rem_euclid(52);
    Ok(())
}

fn decode_intra_chroma_pred_mode(
    cabac: &mut CabacDecoder<'_>,
    st: &mut CabacMbState,
    mb_x: usize,
    mb_y: usize,
) -> Result<u8> {
    let is_intra_nz = |idx: usize| -> usize {
        usize::from(
            matches!(st.mb_kind[idx], CabacMbKind::I4x4 | CabacMbKind::I16x16)
                && st.chroma_mode[idx] != 0,
        )
    };
    let a = st.left_mb(mb_x, mb_y).map_or(0, is_intra_nz);
    let b = st.top_mb(mb_x, mb_y).map_or(0, is_intra_nz);
    if cabac.decode_decision(&mut st.ctxs[64 + a + b])? == 0 {
        return Ok(0);
    }
    if cabac.decode_decision(&mut st.ctxs[67])? == 0 {
        return Ok(1);
    }
    if cabac.decode_decision(&mut st.ctxs[67])? == 0 {
        Ok(2)
    } else {
        Ok(3)
    }
}

fn decode_cbp(
    cabac: &mut CabacDecoder<'_>,
    st: &mut CabacMbState,
    mb_x: usize,
    mb_y: usize,
) -> Result<(u8, u8)> {
    let mut cbp_luma = 0_u8;
    for i8x8 in 0..4_usize {
        let bx8 = i8x8 % 2;
        let by8 = i8x8 / 2;
        let cond_a = if bx8 > 0 {
            u8::from((cbp_luma & (1 << (i8x8 - 1))) == 0)
        } else if let Some(left) = st.left_mb(mb_x, mb_y) {
            if st.mb_kind[left] == CabacMbKind::IPcm {
                0
            } else {
                u8::from((st.cbp_luma[left] & (1 << (by8 * 2 + 1))) == 0)
            }
        } else {
            0
        };
        let cond_b = if by8 > 0 {
            u8::from((cbp_luma & (1 << bx8)) == 0)
        } else if let Some(top) = st.top_mb(mb_x, mb_y) {
            if st.mb_kind[top] == CabacMbKind::IPcm {
                0
            } else {
                u8::from((st.cbp_luma[top] & (1 << (2 + bx8))) == 0)
            }
        } else {
            0
        };
        let ctx_idx = 73 + usize::from(cond_a + 2 * cond_b);
        if cabac.decode_decision(&mut st.ctxs[ctx_idx])? != 0 {
            cbp_luma |= 1 << i8x8;
        }
    }

    let c_a0 = st.left_mb(mb_x, mb_y).map_or(0, |idx| {
        usize::from(st.mb_kind[idx] == CabacMbKind::IPcm || st.cbp_chroma[idx] > 0)
    });
    let c_b0 = st.top_mb(mb_x, mb_y).map_or(0, |idx| {
        usize::from(st.mb_kind[idx] == CabacMbKind::IPcm || st.cbp_chroma[idx] > 0)
    });
    let cbp_chroma = if cabac.decode_decision(&mut st.ctxs[77 + c_a0 + 2 * c_b0])? == 0 {
        0
    } else {
        let c_a1 = st.left_mb(mb_x, mb_y).map_or(0, |idx| {
            usize::from(st.mb_kind[idx] == CabacMbKind::IPcm || st.cbp_chroma[idx] == 2)
        });
        let c_b1 = st.top_mb(mb_x, mb_y).map_or(0, |idx| {
            usize::from(st.mb_kind[idx] == CabacMbKind::IPcm || st.cbp_chroma[idx] == 2)
        });
        if cabac.decode_decision(&mut st.ctxs[81 + c_a1 + 2 * c_b1])? == 0 {
            1
        } else {
            2
        }
    };

    Ok((cbp_luma, cbp_chroma))
}

fn luma_dc_cbf_inc(st: &CabacMbState, mb_x: usize, mb_y: usize) -> usize {
    let check_nb = |nb: Option<usize>| -> usize {
        match nb {
            None => 1,
            Some(idx) => match st.mb_kind[idx] {
                CabacMbKind::IPcm => 1,
                CabacMbKind::I16x16 => usize::from(st.cbf_luma_dc[idx]),
                _ => 0,
            },
        }
    };
    let a = check_nb(st.left_mb(mb_x, mb_y));
    let b = check_nb(st.top_mb(mb_x, mb_y));
    a + 2 * b
}

fn luma_cbf_inc(
    st: &CabacMbState,
    mb_x: usize,
    mb_y: usize,
    blk_idx: usize,
    cur_intra: bool,
    is_16x16_ac: bool,
) -> usize {
    let bx = LUMA_4X4_POS[blk_idx].0 / 4;
    let by = LUMA_4X4_POS[blk_idx].1 / 4;
    let cur_mb = mb_y * st.mb_w + mb_x;
    let unavailable_val = usize::from(cur_intra);

    let cond_a = if bx > 0 {
        usize::from(st.cbf_luma[cur_mb][LUMA_4X4_IDX[by][bx - 1]])
    } else if let Some(left) = st.left_mb(mb_x, mb_y) {
        if st.mb_kind[left] == CabacMbKind::IPcm {
            unavailable_val
        } else if is_16x16_ac && st.mb_kind[left] != CabacMbKind::I16x16 && st.cbp_luma[left] == 0 {
            0
        } else {
            usize::from(st.cbf_luma[left][LUMA_4X4_IDX[by][3]])
        }
    } else {
        unavailable_val
    };

    let cond_b = if by > 0 {
        usize::from(st.cbf_luma[cur_mb][LUMA_4X4_IDX[by - 1][bx]])
    } else if let Some(top) = st.top_mb(mb_x, mb_y) {
        if st.mb_kind[top] == CabacMbKind::IPcm {
            unavailable_val
        } else if is_16x16_ac && st.mb_kind[top] != CabacMbKind::I16x16 && st.cbp_luma[top] == 0 {
            0
        } else {
            usize::from(st.cbf_luma[top][LUMA_4X4_IDX[3][bx]])
        }
    } else {
        unavailable_val
    };

    cond_a + 2 * cond_b
}

fn chroma_dc_cbf_inc(
    st: &CabacMbState,
    mb_x: usize,
    mb_y: usize,
    plane: usize,
    cur_intra: bool,
) -> usize {
    let check_nb = |nb: Option<usize>| -> usize {
        match nb {
            None => usize::from(cur_intra),
            Some(idx) if st.mb_kind[idx] == CabacMbKind::IPcm => usize::from(cur_intra),
            Some(idx) => usize::from(st.cbf_chroma_dc[idx][plane]),
        }
    };
    check_nb(st.left_mb(mb_x, mb_y)) + 2 * check_nb(st.top_mb(mb_x, mb_y))
}

fn chroma_ac_cbf_inc(
    st: &CabacMbState,
    mb_x: usize,
    mb_y: usize,
    plane: usize,
    blk_idx: usize,
    cur_intra: bool,
) -> usize {
    let bx = blk_idx % 2;
    let by = blk_idx / 2;
    let cur_mb = mb_y * st.mb_w + mb_x;
    let unavailable_val = usize::from(cur_intra);

    let cond_a = if bx > 0 {
        usize::from(st.cbf_chroma_ac[cur_mb][plane][by * 2])
    } else if let Some(left) = st.left_mb(mb_x, mb_y) {
        if st.mb_kind[left] == CabacMbKind::IPcm {
            unavailable_val
        } else {
            usize::from(st.cbf_chroma_ac[left][plane][by * 2 + 1])
        }
    } else {
        unavailable_val
    };

    let cond_b = if by > 0 {
        usize::from(st.cbf_chroma_ac[cur_mb][plane][bx])
    } else if let Some(top) = st.top_mb(mb_x, mb_y) {
        if st.mb_kind[top] == CabacMbKind::IPcm {
            unavailable_val
        } else {
            usize::from(st.cbf_chroma_ac[top][plane][2 + bx])
        }
    } else {
        unavailable_val
    };

    cond_a + 2 * cond_b
}

fn decode_residual_block(
    cabac: &mut CabacDecoder<'_>,
    st: &mut CabacMbState,
    cat: ResidualCat,
    cbf_inc: usize,
    coeffs: &mut [i32; 16],
) -> Result<bool> {
    const SIG_OFFSETS: [usize; 5] = [105, 120, 134, 149, 152];
    const LAST_OFFSETS: [usize; 5] = [166, 181, 195, 210, 213];
    const ABS_OFFSETS: [usize; 5] = [227, 237, 247, 257, 266];
    const MAX_COEFFS: [usize; 5] = [16, 15, 16, 4, 15];

    coeffs.fill(0);
    let cat_idx = cat as usize;
    if cabac.decode_decision(&mut st.ctxs[85 + 4 * cat_idx + cbf_inc])? == 0 {
        return Ok(false);
    }

    let max_coeff = MAX_COEFFS[cat_idx];
    let sig_base = SIG_OFFSETS[cat_idx];
    let last_base = LAST_OFFSETS[cat_idx];
    let abs_base = ABS_OFFSETS[cat_idx];

    let mut sig_positions = [0_usize; 16];
    let mut sig_count = 0_usize;
    let mut saw_last = false;
    for i in 0..(max_coeff - 1) {
        if cabac.decode_decision(&mut st.ctxs[sig_base + i])? != 0 {
            sig_positions[sig_count] = i;
            sig_count += 1;
            if cabac.decode_decision(&mut st.ctxs[last_base + i])? != 0 {
                saw_last = true;
                break;
            }
        }
    }
    if !saw_last {
        sig_positions[sig_count] = max_coeff - 1;
        sig_count += 1;
    }

    let max_gt1_ctx = if cat == ResidualCat::ChromaDc { 3 } else { 4 };
    let mut num_eq1 = 0_usize;
    let mut num_gt1 = 0_usize;

    for &scan_i in sig_positions[..sig_count].iter().rev() {
        let ctx0 = if num_gt1 != 0 {
            0
        } else {
            (1 + num_eq1).min(4)
        };
        let level_minus1 = if cabac.decode_decision(&mut st.ctxs[abs_base + ctx0])? == 0 {
            num_eq1 += 1;
            0_u32
        } else {
            let ctx1 = 5 + num_gt1.min(max_gt1_ctx);
            let mut prefix = 1_u32;
            while prefix < 14 && cabac.decode_decision(&mut st.ctxs[abs_base + ctx1])? != 0 {
                prefix += 1;
            }
            let val = if prefix == 14 {
                14 + cabac.decode_egk_bypass(0)?
            } else {
                prefix
            };
            num_gt1 += 1;
            val
        };
        let sign = cabac.decode_bypass()?;
        let level = if sign != 0 {
            -(level_minus1 as i32 + 1)
        } else {
            level_minus1 as i32 + 1
        };
        match cat {
            ResidualCat::ChromaDc => coeffs[scan_i] = level,
            ResidualCat::Intra16x16Ac | ResidualCat::ChromaAc => {
                coeffs[ZIGZAG_4X4[scan_i + 1]] = level;
            }
            ResidualCat::Intra16x16Dc | ResidualCat::Luma4x4 => {
                coeffs[ZIGZAG_4X4[scan_i]] = level;
            }
        }
    }

    Ok(true)
}

struct DecodedChroma {
    dc_cb: [i32; 4],
    dc_cr: [i32; 4],
    ac_cb: [[i32; 16]; 4],
    ac_cr: [[i32; 16]; 4],
}

#[allow(clippy::too_many_arguments)]
fn decode_cabac_chroma_dc_ac(
    cabac: &mut CabacDecoder<'_>,
    st: &mut CabacMbState,
    mb_idx: usize,
    mb_x: usize,
    mb_y: usize,
    cbp_chroma: u8,
    qp_c: u8,
    cur_intra: bool,
) -> Result<DecodedChroma> {
    let mut dc_cb = [0_i32; 4];
    let mut dc_cr = [0_i32; 4];
    if cbp_chroma >= 1 {
        let mut tmp_cb = [0_i32; 16];
        let inc_cb = chroma_dc_cbf_inc(st, mb_x, mb_y, 0, cur_intra);
        let nz_cb = decode_residual_block(cabac, st, ResidualCat::ChromaDc, inc_cb, &mut tmp_cb)?;
        st.cbf_chroma_dc[mb_idx][0] = nz_cb;
        if nz_cb {
            dc_cb.copy_from_slice(&tmp_cb[..4]);
            dc_cb = hadamard_2x2(&dc_cb);
            dequant_chroma_dc(&mut dc_cb, qp_c);
        }

        let mut tmp_cr = [0_i32; 16];
        let inc_cr = chroma_dc_cbf_inc(st, mb_x, mb_y, 1, cur_intra);
        let nz_cr = decode_residual_block(cabac, st, ResidualCat::ChromaDc, inc_cr, &mut tmp_cr)?;
        st.cbf_chroma_dc[mb_idx][1] = nz_cr;
        if nz_cr {
            dc_cr.copy_from_slice(&tmp_cr[..4]);
            dc_cr = hadamard_2x2(&dc_cr);
            dequant_chroma_dc(&mut dc_cr, qp_c);
        }
    }

    let mut ac_cb = [[0_i32; 16]; 4];
    let mut ac_cr = [[0_i32; 16]; 4];
    if cbp_chroma >= 2 {
        for (i, blk) in ac_cb.iter_mut().enumerate() {
            let inc = chroma_ac_cbf_inc(st, mb_x, mb_y, 0, i, cur_intra);
            let nz = decode_residual_block(cabac, st, ResidualCat::ChromaAc, inc, blk)?;
            st.cbf_chroma_ac[mb_idx][0][i] = nz;
            if nz {
                dequant_4x4(blk, qp_c, true);
            }
        }
        for (i, blk) in ac_cr.iter_mut().enumerate() {
            let inc = chroma_ac_cbf_inc(st, mb_x, mb_y, 1, i, cur_intra);
            let nz = decode_residual_block(cabac, st, ResidualCat::ChromaAc, inc, blk)?;
            st.cbf_chroma_ac[mb_idx][1][i] = nz;
            if nz {
                dequant_4x4(blk, qp_c, true);
            }
        }
    }

    Ok(DecodedChroma {
        dc_cb,
        dc_cr,
        ac_cb,
        ac_cr,
    })
}

#[allow(clippy::too_many_arguments)]
fn decode_cabac_intra_chroma(
    cabac: &mut CabacDecoder<'_>,
    st: &mut CabacMbState,
    frame: &mut VideoFrame,
    mb_ctx: &MacroblockContext,
    mb_idx: usize,
    mb_x: usize,
    mb_y: usize,
    cbp_chroma: u8,
    chroma_mode: IntraChromaMode,
    qp: u8,
) -> Result<()> {
    let qp_c = mb_ctx.chroma_qp(qp);
    let chroma = decode_cabac_chroma_dc_ac(cabac, st, mb_idx, mb_x, mb_y, cbp_chroma, qp_c, true)?;

    for (plane_idx, (dc, ac)) in [
        (1, (&chroma.dc_cb, &chroma.ac_cb)),
        (2, (&chroma.dc_cr, &chroma.ac_cr)),
    ] {
        let (top_buf, left_buf, tl) = read_chroma_neighbors(frame, plane_idx, mb_x, mb_y);
        let mut pred = [0_u8; 64];
        predict_intra_8x8_chroma_with_tl(
            chroma_mode,
            top_buf.as_ref(),
            left_buf.as_ref(),
            tl,
            &mut pred,
        );

        let mut recon = pred;
        for blk_idx in 0..4 {
            let mut block = ac[blk_idx];
            block[0] = dc[blk_idx] >> 1;
            let mut res = [0_i32; 16];
            idct_4x4(&block, &mut res);
            let (cx, cy) = CHROMA_4X4_POS[blk_idx];
            for r in 0..4 {
                for c in 0..4 {
                    let idx = (cy + r) * 8 + (cx + c);
                    let val = i32::from(recon[idx]) + res[r * 4 + c];
                    recon[idx] = val.clamp(0, 255) as u8;
                }
            }
        }
        write_chroma_8x8(frame, plane_idx, mb_x, mb_y, &recon);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn decode_cabac_inter_chroma(
    cabac: &mut CabacDecoder<'_>,
    st: &mut CabacMbState,
    frame: &mut VideoFrame,
    mb_ctx: &MacroblockContext,
    mb_idx: usize,
    mb_x: usize,
    mb_y: usize,
    cbp_chroma: u8,
    qp: u8,
) -> Result<()> {
    let qp_c = mb_ctx.chroma_qp(qp);
    let chroma = decode_cabac_chroma_dc_ac(cabac, st, mb_idx, mb_x, mb_y, cbp_chroma, qp_c, false)?;

    for (plane_idx, (dc, ac)) in [
        (1, (&chroma.dc_cb, &chroma.ac_cb)),
        (2, (&chroma.dc_cr, &chroma.ac_cr)),
    ] {
        let plane = &mut frame.buffer.planes_mut()[plane_idx];
        let stride = plane.stride();
        let data = plane.data_mut();
        for (blk_idx, &(cx, cy)) in CHROMA_4X4_POS.iter().enumerate() {
            let mut block = ac[blk_idx];
            block[0] = dc[blk_idx] >> 1;
            let mut res = [0_i32; 16];
            idct_4x4(&block, &mut res);
            for r in 0..4 {
                for c in 0..4 {
                    let idx = (mb_y * 8 + cy + r) * stride + (mb_x * 8 + cx + c);
                    data[idx] = (i32::from(data[idx]) + res[r * 4 + c]).clamp(0, 255) as u8;
                }
            }
        }
    }
    Ok(())
}
