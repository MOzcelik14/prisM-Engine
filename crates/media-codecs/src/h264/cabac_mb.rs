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
use crate::h264::dpb::ReferenceFrame;
use crate::h264::intra::{
    Intra4x4Mode, Intra4x4Neighbors, Intra8x8Neighbors, Intra16x16Mode, Intra16x16Neighbors,
    IntraChromaMode, predict_intra_4x4, predict_intra_8x8, predict_intra_8x8_chroma_with_tl,
    predict_intra_16x16,
};
use crate::h264::macroblock::{
    CHROMA_4X4_POS, LUMA_4X4_IDX, LUMA_4X4_POS, MacroblockContext, copy_mc_rect, copy_mc_rect_bi,
    copy_mc_rect_bi_explicit, copy_mc_rect_weighted, implicit_bipred_weights, intra4x4_from_u8,
    parse_chroma_mode, read_4x4_neighbors, read_8x8_neighbors, read_16x16_neighbors,
    read_chroma_neighbors, write_chroma_8x8, write_ipcm_mb, write_luma_16x16,
};
use crate::h264::slice::{PredWeightTable, SliceType};
use crate::h264::transform::{
    ZIGZAG_8X8, dequant_4x4_scaled, dequant_8x8_scaled, dequant_chroma_dc_scaled,
    dequant_luma_dc_scaled, hadamard_2x2, hadamard_4x4, idct_4x4, idct_8x8,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CabacMbKind {
    I4x4,
    I16x16,
    IPcm,
    PSkip,
    BSkip,
    BDirect,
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

/// Parameters required to decode a CABAC P-slice.
pub(crate) struct PSliceInfo<'a> {
    pub ref_l0: &'a [ReferenceFrame],
    pub num_ref_idx_l0_active_minus1: u32,
    pub cabac_init_idc: u8,
    pub transform_8x8_mode_flag: bool,
    pub pred_weight_table: Option<&'a PredWeightTable>,
}

/// Parameters required to decode a CABAC B-slice.
pub(crate) struct BSliceInfo<'a> {
    pub ref_l0: &'a [ReferenceFrame],
    pub ref_l1: &'a [ReferenceFrame],
    pub num_ref_idx_l0_active_minus1: u32,
    pub num_ref_idx_l1_active_minus1: u32,
    pub cabac_init_idc: u8,
    pub cur_poc: i32,
    pub weighted_bipred_idc: u8,
    pub direct_spatial_mv_pred_flag: bool,
    pub direct_8x8_inference_flag: bool,
    pub transform_8x8_mode_flag: bool,
    pub pred_weight_table: Option<&'a PredWeightTable>,
}

pub(crate) struct CabacMbState {
    mb_w: usize,
    transform_8x8_mode_flag: bool,
    ctxs: [ContextModel; CABAC_NUM_CONTEXTS],
    mb_kind: Vec<CabacMbKind>,
    is_8x8_dct: Vec<bool>,
    cbp_luma: Vec<u8>,
    cbp_chroma: Vec<u8>,
    chroma_mode: Vec<u8>,
    prev_qp_delta_nz: bool,
    abs_mvd_x: [Vec<[u16; 16]>; 2],
    abs_mvd_y: [Vec<[u16; 16]>; 2],
    is_direct_blk: Vec<[bool; 16]>,
    cbf_luma_dc: Vec<bool>,
    cbf_luma: Vec<[bool; 16]>,
    cbf_chroma_dc: Vec<[bool; 2]>,
    cbf_chroma_ac: Vec<[[bool; 4]; 2]>,
}

impl Default for CabacMbState {
    fn default() -> Self {
        Self {
            mb_w: 0,
            transform_8x8_mode_flag: false,
            ctxs: [ContextModel::init(0, 0, 26); 460],
            mb_kind: Vec::new(),
            is_8x8_dct: Vec::new(),
            cbp_luma: Vec::new(),
            cbp_chroma: Vec::new(),
            chroma_mode: Vec::new(),
            prev_qp_delta_nz: false,
            abs_mvd_x: [Vec::new(), Vec::new()],
            abs_mvd_y: [Vec::new(), Vec::new()],
            is_direct_blk: Vec::new(),
            cbf_luma_dc: Vec::new(),
            cbf_luma: Vec::new(),
            cbf_chroma_dc: Vec::new(),
            cbf_chroma_ac: Vec::new(),
        }
    }
}

impl CabacMbState {
    fn new(
        mb_w: usize,
        total_mbs: usize,
        slice_type: SliceType,
        cabac_init_idc: u8,
        slice_qp: i32,
        transform_8x8_mode_flag: bool,
    ) -> Self {
        let mut st = Self::default();
        st.prepare(
            mb_w,
            total_mbs,
            slice_type,
            cabac_init_idc,
            slice_qp,
            transform_8x8_mode_flag,
        );
        st
    }

    fn prepare(
        &mut self,
        mb_w: usize,
        total_mbs: usize,
        slice_type: SliceType,
        cabac_init_idc: u8,
        slice_qp: i32,
        transform_8x8_mode_flag: bool,
    ) {
        let default_kind = match slice_type {
            SliceType::B => CabacMbKind::BSkip,
            _ => CabacMbKind::PSkip,
        };
        self.mb_w = mb_w;
        self.transform_8x8_mode_flag = transform_8x8_mode_flag;
        self.ctxs = init_cabac_contexts(slice_type, cabac_init_idc, slice_qp);
        self.prev_qp_delta_nz = false;

        if self.mb_kind.len() == total_mbs {
            self.mb_kind.fill(default_kind);
            self.is_8x8_dct.fill(false);
            self.cbp_luma.fill(0);
            self.cbp_chroma.fill(0);
            self.chroma_mode.fill(0);
            self.abs_mvd_x[0].fill([0; 16]);
            self.abs_mvd_x[1].fill([0; 16]);
            self.abs_mvd_y[0].fill([0; 16]);
            self.abs_mvd_y[1].fill([0; 16]);
            self.is_direct_blk.fill([false; 16]);
            self.cbf_luma_dc.fill(false);
            self.cbf_luma.fill([false; 16]);
            self.cbf_chroma_dc.fill([false; 2]);
            self.cbf_chroma_ac.fill([[false; 4]; 2]);
        } else {
            self.mb_kind.resize(total_mbs, default_kind);
            self.mb_kind.fill(default_kind);
            self.is_8x8_dct.resize(total_mbs, false);
            self.is_8x8_dct.fill(false);
            self.cbp_luma.resize(total_mbs, 0);
            self.cbp_luma.fill(0);
            self.cbp_chroma.resize(total_mbs, 0);
            self.cbp_chroma.fill(0);
            self.chroma_mode.resize(total_mbs, 0);
            self.chroma_mode.fill(0);
            self.abs_mvd_x[0].resize(total_mbs, [0; 16]);
            self.abs_mvd_x[0].fill([0; 16]);
            self.abs_mvd_x[1].resize(total_mbs, [0; 16]);
            self.abs_mvd_x[1].fill([0; 16]);
            self.abs_mvd_y[0].resize(total_mbs, [0; 16]);
            self.abs_mvd_y[0].fill([0; 16]);
            self.abs_mvd_y[1].resize(total_mbs, [0; 16]);
            self.abs_mvd_y[1].fill([0; 16]);
            self.is_direct_blk.resize(total_mbs, [false; 16]);
            self.is_direct_blk.fill([false; 16]);
            self.cbf_luma_dc.resize(total_mbs, false);
            self.cbf_luma_dc.fill(false);
            self.cbf_luma.resize(total_mbs, [false; 16]);
            self.cbf_luma.fill([false; 16]);
            self.cbf_chroma_dc.resize(total_mbs, [false; 2]);
            self.cbf_chroma_dc.fill([false; 2]);
            self.cbf_chroma_ac.resize(total_mbs, [[false; 4]; 2]);
            self.cbf_chroma_ac.fill([[false; 4]; 2]);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn set_rect_mvd_list(
        &mut self,
        list: usize,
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
                self.abs_mvd_x[list][mb_idx][blk] = mx;
                self.abs_mvd_y[list][mb_idx][blk] = my;
            }
        }
    }

    fn set_rect_direct_blk(
        &mut self,
        mb_idx: usize,
        bx: usize,
        by: usize,
        bw4: usize,
        bh4: usize,
        val: bool,
    ) {
        for dy in 0..bh4 {
            for dx in 0..bw4 {
                self.is_direct_blk[mb_idx][LUMA_4X4_IDX[by + dy][bx + dx]] = val;
            }
        }
    }

    fn is_direct_at_4x4(&self, x4: isize, y4: isize) -> bool {
        if x4 < 0 || y4 < 0 || x4 >= (self.mb_w * 4) as isize {
            return false;
        }
        let ux = x4 as usize;
        let uy = y4 as usize;
        let mb_idx = (uy / 4) * self.mb_w + (ux / 4);
        let blk = LUMA_4X4_IDX[uy % 4][ux % 4];
        self.is_direct_blk[mb_idx][blk]
    }

    fn left_mb(&self, mb_x: usize, mb_y: usize) -> Option<usize> {
        (mb_x > 0).then(|| mb_y * self.mb_w + (mb_x - 1))
    }

    fn top_mb(&self, mb_x: usize, mb_y: usize) -> Option<usize> {
        (mb_y > 0).then(|| (mb_y - 1) * self.mb_w + mb_x)
    }

    fn neighbor_mvd_list(&self, list: usize, x4: isize, y4: isize, comp: usize) -> u16 {
        if x4 < 0 || y4 < 0 || x4 >= (self.mb_w * 4) as isize {
            return 0;
        }
        let ux = x4 as usize;
        let uy = y4 as usize;
        let mb_idx = (uy / 4) * self.mb_w + (ux / 4);
        let blk = LUMA_4X4_IDX[uy % 4][ux % 4];
        if comp == 0 {
            self.abs_mvd_x[list][mb_idx][blk]
        } else {
            self.abs_mvd_y[list][mb_idx][blk]
        }
    }

    fn clear_inter_mb(&mut self, mb_idx: usize) {
        self.abs_mvd_x[0][mb_idx].fill(0);
        self.abs_mvd_y[0][mb_idx].fill(0);
        self.abs_mvd_x[1][mb_idx].fill(0);
        self.abs_mvd_y[1][mb_idx].fill(0);
        self.is_direct_blk[mb_idx].fill(false);
        self.is_8x8_dct[mb_idx] = false;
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
        self.clear_inter_mb(mb_idx);
        self.cbf_luma_dc[mb_idx] = true;
        self.cbf_luma[mb_idx].fill(true);
        self.cbf_chroma_dc[mb_idx].fill(true);
        self.cbf_chroma_ac[mb_idx] = [[true; 4]; 2];
        mb_ctx.mb_is_intra[mb_idx] = true;
        mb_ctx.intra4x4_modes[mb_idx].fill(Intra4x4Mode::Dc);
        mb_ctx.set_rect_mv_list(0, mb_x, mb_y, 0, 0, 4, 4, (0, 0), -1);
        mb_ctx.set_rect_mv_list(1, mb_x, mb_y, 0, 0, 4, 4, (0, 0), -1);
    }

    fn mark_skip(&mut self, mb_idx: usize, kind: CabacMbKind) {
        self.mb_kind[mb_idx] = kind;
        self.cbp_luma[mb_idx] = 0;
        self.cbp_chroma[mb_idx] = 0;
        self.chroma_mode[mb_idx] = 0;
        self.prev_qp_delta_nz = false;
        self.clear_inter_mb(mb_idx);
        self.is_direct_blk[mb_idx].fill(true);
        self.cbf_luma_dc[mb_idx] = false;
        self.cbf_luma[mb_idx].fill(false);
        self.cbf_chroma_dc[mb_idx].fill(false);
        self.cbf_chroma_ac[mb_idx] = [[false; 4]; 2];
    }
}

/// Decodes a CABAC I-slice (`I_4x4`, `I_8x8`, `I_16x16`, `I_PCM`) into `frame`.
pub fn decode_cabac_i_slice(
    cabac: &mut CabacDecoder<'_>,
    frame: &mut VideoFrame,
    mb_ctx: &mut MacroblockContext,
    total_mbs: usize,
    transform_8x8_mode_flag: bool,
) -> Result<()> {
    let mut st = CabacMbState::new(
        mb_ctx.mb_w,
        total_mbs,
        SliceType::I,
        0,
        mb_ctx.qp,
        transform_8x8_mode_flag,
    );
    decode_cabac_i_slice_with_state(
        cabac,
        frame,
        mb_ctx,
        total_mbs,
        transform_8x8_mode_flag,
        &mut st,
    )
}

pub(crate) fn decode_cabac_i_slice_with_state(
    cabac: &mut CabacDecoder<'_>,
    frame: &mut VideoFrame,
    mb_ctx: &mut MacroblockContext,
    total_mbs: usize,
    transform_8x8_mode_flag: bool,
    st: &mut CabacMbState,
) -> Result<()> {
    st.prepare(
        mb_ctx.mb_w,
        total_mbs,
        SliceType::I,
        0,
        mb_ctx.qp,
        transform_8x8_mode_flag,
    );
    for mb_idx in 0..total_mbs {
        let mb_x = mb_idx % mb_ctx.mb_w;
        let mb_y = mb_idx / mb_ctx.mb_w;
        let mb_type = decode_i_slice_mb_type(cabac, st, mb_x, mb_y)?;
        decode_cabac_intra_mb(cabac, st, frame, mb_ctx, mb_idx, mb_x, mb_y, mb_type)?;
        let eos = cabac.decode_terminate()?;
        if eos == 1 {
            break;
        }
    }
    Ok(())
}

/// Decodes a CABAC P-slice (`P_Skip`, `P_L0_*`, `P_8x8`, Intra-in-P) into `frame`.
pub(crate) fn decode_cabac_p_slice(
    cabac: &mut CabacDecoder<'_>,
    frame: &mut VideoFrame,
    info: &PSliceInfo<'_>,
    mb_ctx: &mut MacroblockContext,
    total_mbs: usize,
    st: &mut CabacMbState,
) -> Result<()> {
    st.prepare(
        mb_ctx.mb_w,
        total_mbs,
        SliceType::P,
        info.cabac_init_idc,
        mb_ctx.qp,
        info.transform_8x8_mode_flag,
    );
    for mb_idx in 0..total_mbs {
        let mb_x = mb_idx % mb_ctx.mb_w;
        let mb_y = mb_idx / mb_ctx.mb_w;
        if decode_mb_skip_flag(cabac, st, mb_x, mb_y)? {
            let (mv_x, mv_y) = mb_ctx.predict_mv_pskip(mb_x, mb_y);
            mb_ctx.set_rect_mv_list(0, mb_x, mb_y, 0, 0, 4, 4, (mv_x, mv_y), 0);
            mb_ctx.mb_is_intra[mb_idx] = false;
            mb_ctx.mb_qps[mb_idx] = mb_ctx.qp as u8;
            st.mark_skip(mb_idx, CabacMbKind::PSkip);
            let r0 = get_ref_frame(info.ref_l0, 0, "L0")?;
            render_p_mc(
                r0,
                frame,
                info.pred_weight_table,
                0,
                (mb_x * 16, mb_y * 16, 16, 16),
                (mv_x, mv_y),
            );
        } else {
            let b0 = cabac.decode_decision(&mut st.ctxs[14])?;
            if b0 == 0 {
                decode_cabac_inter_mb(cabac, st, frame, info, mb_ctx, mb_idx, mb_x, mb_y)?;
            } else {
                let intra_type = decode_p_intra_mb_type(cabac, st)?;
                decode_cabac_intra_mb(cabac, st, frame, mb_ctx, mb_idx, mb_x, mb_y, intra_type)?;
            }
        }
        let eos = cabac.decode_terminate()?;
        if eos == 1 {
            break;
        }
    }
    Ok(())
}

/// Decodes a CABAC B-slice (`B_Skip`, `B_Direct_16x16`, `B_*`, `B_8x8`, Intra-in-B) into `frame`.
pub(crate) fn decode_cabac_b_slice(
    cabac: &mut CabacDecoder<'_>,
    frame: &mut VideoFrame,
    info: &BSliceInfo<'_>,
    mb_ctx: &mut MacroblockContext,
    total_mbs: usize,
    st: &mut CabacMbState,
) -> Result<()> {
    st.prepare(
        mb_ctx.mb_w,
        total_mbs,
        SliceType::B,
        info.cabac_init_idc,
        mb_ctx.qp,
        info.transform_8x8_mode_flag,
    );
    for mb_idx in 0..total_mbs {
        let mb_x = mb_idx % mb_ctx.mb_w;
        let mb_y = mb_idx / mb_ctx.mb_w;
        if decode_b_mb_skip_flag(cabac, st, mb_x, mb_y)? {
            st.mark_skip(mb_idx, CabacMbKind::BSkip);
            mb_ctx.mb_is_intra[mb_idx] = false;
            mb_ctx.mb_qps[mb_idx] = mb_ctx.qp as u8;
            apply_direct_16x16(frame, info, mb_ctx, mb_idx, mb_x, mb_y)?;
        } else {
            let mb_type = decode_b_slice_mb_type(cabac, st, mb_x, mb_y)?;
            match mb_type {
                0 => {
                    st.mb_kind[mb_idx] = CabacMbKind::BDirect;
                    st.clear_inter_mb(mb_idx);
                    st.is_direct_blk[mb_idx].fill(true);
                    mb_ctx.mb_is_intra[mb_idx] = false;
                    mb_ctx.intra4x4_modes[mb_idx].fill(Intra4x4Mode::Dc);
                    apply_direct_16x16(frame, info, mb_ctx, mb_idx, mb_x, mb_y)?;
                    decode_cabac_inter_residual(
                        cabac,
                        st,
                        frame,
                        mb_ctx,
                        mb_idx,
                        mb_x,
                        mb_y,
                        info.direct_8x8_inference_flag,
                    )?;
                }
                1..=22 => {
                    decode_cabac_b_inter_mb(
                        cabac, st, frame, info, mb_ctx, mb_idx, mb_x, mb_y, mb_type,
                    )?;
                }
                23..=48 => {
                    decode_cabac_intra_mb(
                        cabac,
                        st,
                        frame,
                        mb_ctx,
                        mb_idx,
                        mb_x,
                        mb_y,
                        mb_type - 23,
                    )?;
                }
                other => {
                    return Err(MediaError::InvalidData(format!(
                        "invalid CABAC B-slice mb_type {other}"
                    )));
                }
            }
        }
        let eos = cabac.decode_terminate()?;
        if eos == 1 {
            break;
        }
    }
    Ok(())
}

fn get_ref_frame<'a>(
    refs: &'a [ReferenceFrame],
    idx: u32,
    list_name: &str,
) -> Result<&'a VideoFrame> {
    refs.get(idx as usize).map(|r| &r.frame).ok_or_else(|| {
        MediaError::InvalidData(format!(
            "H.264 {list_name} reference index {idx} out of range (len={})",
            refs.len()
        ))
    })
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

fn decode_b_mb_skip_flag(
    cabac: &mut CabacDecoder<'_>,
    st: &mut CabacMbState,
    mb_x: usize,
    mb_y: usize,
) -> Result<bool> {
    let a = st
        .left_mb(mb_x, mb_y)
        .map_or(0, |idx| usize::from(st.mb_kind[idx] != CabacMbKind::BSkip));
    let b = st
        .top_mb(mb_x, mb_y)
        .map_or(0, |idx| usize::from(st.mb_kind[idx] != CabacMbKind::BSkip));
    Ok(cabac.decode_decision(&mut st.ctxs[24 + a + b])? != 0)
}

fn decode_b_slice_mb_type(
    cabac: &mut CabacDecoder<'_>,
    st: &mut CabacMbState,
    mb_x: usize,
    mb_y: usize,
) -> Result<u32> {
    let non_direct = |idx: usize| -> usize {
        usize::from(!matches!(
            st.mb_kind[idx],
            CabacMbKind::BSkip | CabacMbKind::BDirect
        ))
    };
    let a = st.left_mb(mb_x, mb_y).map_or(0, non_direct);
    let b = st.top_mb(mb_x, mb_y).map_or(0, non_direct);
    if cabac.decode_decision(&mut st.ctxs[27 + a + b])? == 0 {
        return Ok(0); // B_Direct_16x16
    }
    if cabac.decode_decision(&mut st.ctxs[30])? == 0 {
        return Ok(1 + u32::from(cabac.decode_decision(&mut st.ctxs[32])?));
    }
    if cabac.decode_decision(&mut st.ctxs[31])? == 0 {
        let b3 = u32::from(cabac.decode_decision(&mut st.ctxs[32])?);
        let b4 = u32::from(cabac.decode_decision(&mut st.ctxs[32])?);
        let b5 = u32::from(cabac.decode_decision(&mut st.ctxs[32])?);
        return Ok(3 + ((b3 << 2) | (b4 << 1) | b5));
    }
    if cabac.decode_decision(&mut st.ctxs[32])? == 0 {
        let b4 = u32::from(cabac.decode_decision(&mut st.ctxs[32])?);
        let b5 = u32::from(cabac.decode_decision(&mut st.ctxs[32])?);
        let b6 = u32::from(cabac.decode_decision(&mut st.ctxs[32])?);
        return Ok(12 + ((b4 << 2) | (b5 << 1) | b6));
    }
    if cabac.decode_decision(&mut st.ctxs[32])? != 0 {
        return if cabac.decode_decision(&mut st.ctxs[32])? == 0 {
            Ok(11) // B_L1_L0_8x16
        } else {
            Ok(22) // B_8x8
        };
    }
    if cabac.decode_decision(&mut st.ctxs[32])? == 0 {
        return Ok(20 + u32::from(cabac.decode_decision(&mut st.ctxs[32])?));
    }
    // Intra-in-B prefix `111101`, followed by Intra suffix (offset by +23).
    decode_b_intra_mb_type(cabac, st).map(|v| 23 + v)
}

fn decode_b_intra_mb_type(cabac: &mut CabacDecoder<'_>, st: &mut CabacMbState) -> Result<u32> {
    if cabac.decode_decision(&mut st.ctxs[32])? == 0 {
        return Ok(0);
    }
    if cabac.decode_terminate()? == 1 {
        return Ok(25);
    }
    let cbp_luma = u32::from(cabac.decode_decision(&mut st.ctxs[33])?) * 12;
    let cbp_chroma = if cabac.decode_decision(&mut st.ctxs[34])? == 0 {
        0
    } else {
        1 + u32::from(cabac.decode_decision(&mut st.ctxs[34])?)
    };
    let pred_b0 = u32::from(cabac.decode_decision(&mut st.ctxs[35])?);
    let pred_b1 = u32::from(cabac.decode_decision(&mut st.ctxs[35])?);
    Ok(1 + cbp_luma + cbp_chroma * 4 + ((pred_b0 << 1) | pred_b1))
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

const SIG_8X8_FRAME_INC: [usize; 63] = [
    0, 1, 2, 3, 4, 5, 5, 4, 4, 3, 3, 4, 4, 4, 5, 5, 4, 4, 4, 4, 3, 3, 6, 7, 7, 7, 8, 9, 10, 9, 8,
    7, 7, 6, 11, 12, 13, 11, 6, 7, 8, 9, 14, 10, 9, 8, 6, 11, 12, 13, 11, 6, 9, 14, 10, 9, 11, 12,
    13, 11, 14, 10, 12,
];

const LAST_8X8_FRAME_INC: [usize; 63] = [
    0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2,
    3, 3, 3, 3, 3, 3, 3, 3, 4, 4, 4, 4, 4, 4, 4, 4, 5, 5, 5, 5, 6, 6, 6, 6, 7, 7, 7, 7, 8, 8, 8,
];

fn decode_transform_size_8x8_flag(
    cabac: &mut CabacDecoder<'_>,
    st: &mut CabacMbState,
    mb_x: usize,
    mb_y: usize,
) -> Result<bool> {
    let a = st
        .left_mb(mb_x, mb_y)
        .map_or(0, |idx| usize::from(st.is_8x8_dct[idx]));
    let b = st
        .top_mb(mb_x, mb_y)
        .map_or(0, |idx| usize::from(st.is_8x8_dct[idx]));
    Ok(cabac.decode_decision(&mut st.ctxs[399 + a + b])? != 0)
}

fn decode_residual_block_8x8(
    cabac: &mut CabacDecoder<'_>,
    st: &mut CabacMbState,
    coeffs: &mut [i32; 64],
) -> Result<()> {
    coeffs.fill(0);
    let mut sig_positions = [0_usize; 64];
    let mut sig_count = 0_usize;
    let mut saw_last = false;
    for i in 0..63_usize {
        if cabac.decode_decision(&mut st.ctxs[402 + SIG_8X8_FRAME_INC[i]])? != 0 {
            sig_positions[sig_count] = i;
            sig_count += 1;
            if cabac.decode_decision(&mut st.ctxs[417 + LAST_8X8_FRAME_INC[i]])? != 0 {
                saw_last = true;
                break;
            }
        }
    }
    if !saw_last {
        sig_positions[sig_count] = 63;
        sig_count += 1;
    }

    let mut num_eq1 = 0_usize;
    let mut num_gt1 = 0_usize;
    for &scan_i in sig_positions[..sig_count].iter().rev() {
        let ctx0 = if num_gt1 != 0 {
            0
        } else {
            (1 + num_eq1).min(4)
        };
        let level_minus1 = if cabac.decode_decision(&mut st.ctxs[426 + ctx0])? == 0 {
            num_eq1 += 1;
            0_u32
        } else {
            let ctx1 = 5 + num_gt1.min(4);
            let mut prefix = 1_u32;
            while prefix < 14 && cabac.decode_decision(&mut st.ctxs[426 + ctx1])? != 0 {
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
        coeffs[ZIGZAG_8X8[scan_i]] = level;
    }
    Ok(())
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
    mb_ctx.set_rect_mv_list(0, mb_x, mb_y, 0, 0, 4, 4, (0, 0), -1);
    mb_ctx.set_rect_mv_list(1, mb_x, mb_y, 0, 0, 4, 4, (0, 0), -1);
    st.clear_inter_mb(mb_idx);

    match mb_type {
        0 => {
            if st.transform_8x8_mode_flag && decode_transform_size_8x8_flag(cabac, st, mb_x, mb_y)?
            {
                decode_cabac_i8x8(cabac, st, frame, mb_ctx, mb_idx, mb_x, mb_y)
            } else {
                decode_cabac_i4x4(cabac, st, frame, mb_ctx, mb_idx, mb_x, mb_y)
            }
        }
        1..=24 => {
            st.is_8x8_dct[mb_idx] = false;
            decode_cabac_i16x16(cabac, st, frame, mb_ctx, mb_idx, mb_x, mb_y, mb_type)
        }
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

fn decode_cabac_i8x8(
    cabac: &mut CabacDecoder<'_>,
    st: &mut CabacMbState,
    frame: &mut VideoFrame,
    mb_ctx: &mut MacroblockContext,
    mb_idx: usize,
    mb_x: usize,
    mb_y: usize,
) -> Result<()> {
    st.mb_kind[mb_idx] = CabacMbKind::I4x4;
    st.is_8x8_dct[mb_idx] = true;
    let mut modes = [Intra4x4Mode::Dc; 4];
    for (quad, slot) in modes.iter_mut().enumerate() {
        let mpm = mb_ctx.predicted_intra4x4_mode(mb_x, mb_y, quad * 4);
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
        mb_ctx.intra4x4_modes[mb_idx][quad * 4..quad * 4 + 4].fill(mode);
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

    for (quad, &mode) in modes.iter().enumerate() {
        let x0 = mb_x * 16 + (quad % 2) * 8;
        let y0 = mb_y * 16 + (quad / 2) * 8;
        let (top_buf, tr_buf, left_buf, tl) =
            read_8x8_neighbors(frame, mb_ctx.mb_w, mb_x, mb_y, quad);
        let mut pred = [0_u8; 64];
        predict_intra_8x8(
            mode,
            &Intra8x8Neighbors {
                top: top_buf.as_ref(),
                top_right: tr_buf.as_ref(),
                left: left_buf.as_ref(),
                top_left: tl,
            },
            &mut pred,
        );

        let mut res = [0_i32; 64];
        let has_coeff = (cbp_luma & (1 << quad)) != 0;
        if has_coeff {
            let mut coeffs = [0_i32; 64];
            decode_residual_block_8x8(cabac, st, &mut coeffs)?;
            dequant_8x8_scaled(&mut coeffs, qp, &mb_ctx.scaling_lists.scaling_8x8[0]);
            idct_8x8(&coeffs, &mut res);
        }
        st.cbf_luma[mb_idx][quad * 4..quad * 4 + 4].fill(has_coeff);

        let y_plane = &mut frame.buffer.planes_mut()[0];
        let stride = y_plane.stride();
        let data = y_plane.data_mut();
        for r in 0..8 {
            for c in 0..8 {
                let val = i32::from(pred[r * 8 + c]) + res[r * 8 + c];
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
    st.is_8x8_dct[mb_idx] = false;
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
                dequant_4x4_scaled(&mut coeffs, qp, false, &mb_ctx.scaling_lists.scaling_4x4[0]);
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
    dequant_luma_dc_scaled(
        &mut dc_transformed,
        qp,
        mb_ctx.scaling_lists.scaling_4x4[0][0],
    );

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
    for (blk_idx, &(bx_px, by_px)) in LUMA_4X4_POS.iter().enumerate() {
        let mut ac = [0_i32; 16];
        if cbp_luma != 0 {
            let ac_inc = luma_cbf_inc(st, mb_x, mb_y, blk_idx, true, true);
            let ac_nz =
                decode_residual_block(cabac, st, ResidualCat::Intra16x16Ac, ac_inc, &mut ac)?;
            st.cbf_luma[mb_idx][blk_idx] = ac_nz;
            if ac_nz {
                dequant_4x4_scaled(&mut ac, qp, true, &mb_ctx.scaling_lists.scaling_4x4[0]);
            }
        }
        ac[0] = dc_transformed[(by_px / 4) * 4 + (bx_px / 4)];
        let mut res = [0_i32; 16];
        idct_4x4(&ac, &mut res);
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BPredDir {
    L0,
    L1,
    Bi,
}

impl BPredDir {
    fn uses_l0(self) -> bool {
        matches!(self, Self::L0 | Self::Bi)
    }

    fn uses_l1(self) -> bool {
        matches!(self, Self::L1 | Self::Bi)
    }
}

const B_PART_DIRS: [(BPredDir, BPredDir); 9] = [
    (BPredDir::L0, BPredDir::L0),
    (BPredDir::L1, BPredDir::L1),
    (BPredDir::L0, BPredDir::L1),
    (BPredDir::L1, BPredDir::L0),
    (BPredDir::L0, BPredDir::Bi),
    (BPredDir::L1, BPredDir::Bi),
    (BPredDir::Bi, BPredDir::L0),
    (BPredDir::Bi, BPredDir::L1),
    (BPredDir::Bi, BPredDir::Bi),
];

#[derive(Clone, Copy)]
struct BSubMbSpec {
    dir: Option<BPredDir>,
    pw4: usize,
    ph4: usize,
    cols: usize,
    rows: usize,
}

const B_SUB_MB_SPECS: [BSubMbSpec; 13] = [
    BSubMbSpec {
        dir: None,
        pw4: 1,
        ph4: 1,
        cols: 2,
        rows: 2,
    },
    BSubMbSpec {
        dir: Some(BPredDir::L0),
        pw4: 2,
        ph4: 2,
        cols: 1,
        rows: 1,
    },
    BSubMbSpec {
        dir: Some(BPredDir::L1),
        pw4: 2,
        ph4: 2,
        cols: 1,
        rows: 1,
    },
    BSubMbSpec {
        dir: Some(BPredDir::Bi),
        pw4: 2,
        ph4: 2,
        cols: 1,
        rows: 1,
    },
    BSubMbSpec {
        dir: Some(BPredDir::L0),
        pw4: 2,
        ph4: 1,
        cols: 1,
        rows: 2,
    },
    BSubMbSpec {
        dir: Some(BPredDir::L0),
        pw4: 1,
        ph4: 2,
        cols: 2,
        rows: 1,
    },
    BSubMbSpec {
        dir: Some(BPredDir::L1),
        pw4: 2,
        ph4: 1,
        cols: 1,
        rows: 2,
    },
    BSubMbSpec {
        dir: Some(BPredDir::L1),
        pw4: 1,
        ph4: 2,
        cols: 2,
        rows: 1,
    },
    BSubMbSpec {
        dir: Some(BPredDir::Bi),
        pw4: 2,
        ph4: 1,
        cols: 1,
        rows: 2,
    },
    BSubMbSpec {
        dir: Some(BPredDir::Bi),
        pw4: 1,
        ph4: 2,
        cols: 2,
        rows: 1,
    },
    BSubMbSpec {
        dir: Some(BPredDir::L0),
        pw4: 1,
        ph4: 1,
        cols: 2,
        rows: 2,
    },
    BSubMbSpec {
        dir: Some(BPredDir::L1),
        pw4: 1,
        ph4: 1,
        cols: 2,
        rows: 2,
    },
    BSubMbSpec {
        dir: Some(BPredDir::Bi),
        pw4: 1,
        ph4: 1,
        cols: 2,
        rows: 2,
    },
];

struct DirectBase {
    ref0: i8,
    ref1: i8,
    mv0: (i32, i32),
    mv1: (i32, i32),
    direct_zero: bool,
}

fn min_non_negative_ref(r_a: i8, r_b: i8, r_c: i8) -> i8 {
    let mut best = i8::MAX;
    for r in [r_a, r_b, r_c] {
        if r >= 0 && r < best {
            best = r;
        }
    }
    if best == i8::MAX { -1 } else { best }
}

fn col_zero_at(info: &BSliceInfo<'_>, mb_idx: usize, blk: usize) -> bool {
    info.ref_l1
        .first()
        .and_then(|col| col.col_zero.get(mb_idx))
        .is_some_and(|flags| flags[blk])
}

fn derive_spatial_direct_base(
    mb_ctx: &MacroblockContext,
    info: &BSliceInfo<'_>,
    mb_x: usize,
    mb_y: usize,
) -> Result<DirectBase> {
    if !info.direct_spatial_mv_pred_flag {
        return Err(MediaError::UnsupportedFormat(
            "H.264 temporal direct prediction is not implemented".to_owned(),
        ));
    }
    let x4 = (mb_x * 4) as isize;
    let y4 = (mb_y * 4) as isize;
    let derive_ref = |list: usize| {
        let ra = mb_ctx.ref_at_4x4_list(list, x4 - 1, y4).unwrap_or(-1);
        let rb = mb_ctx.ref_at_4x4_list(list, x4, y4 - 1).unwrap_or(-1);
        let rc = mb_ctx
            .neighbor_c_or_d_list(list, mb_x, mb_y, 0, 0, 4)
            .map_or(-1, |(_, r)| r);
        min_non_negative_ref(ra, rb, rc)
    };
    let ref0 = derive_ref(0);
    let ref1 = derive_ref(1);
    if ref0 < 0 && ref1 < 0 {
        return Ok(DirectBase {
            ref0: 0,
            ref1: 0,
            mv0: (0, 0),
            mv1: (0, 0),
            direct_zero: true,
        });
    }
    let mv0 = if ref0 >= 0 {
        mb_ctx.predict_mv_4x4_list(0, mb_x, mb_y, 0, 0, 4, ref0)
    } else {
        (0, 0)
    };
    let mv1 = if ref1 >= 0 {
        mb_ctx.predict_mv_4x4_list(1, mb_x, mb_y, 0, 0, 4, ref1)
    } else {
        (0, 0)
    };
    Ok(DirectBase {
        ref0,
        ref1,
        mv0,
        mv1,
        direct_zero: false,
    })
}

#[allow(clippy::too_many_arguments)]
fn populate_direct_quadrant(
    info: &BSliceInfo<'_>,
    mb_ctx: &mut MacroblockContext,
    mb_idx: usize,
    mb_x: usize,
    mb_y: usize,
    base: &DirectBase,
    bx: usize,
    by: usize,
) {
    if info.direct_8x8_inference_flag {
        let corner_blk = LUMA_4X4_IDX[(by / 2) * 3][(bx / 2) * 3];
        let col_zero = !base.direct_zero && col_zero_at(info, mb_idx, corner_blk);
        let mv0 = if col_zero && base.ref0 == 0 {
            (0, 0)
        } else {
            base.mv0
        };
        let mv1 = if col_zero && base.ref1 == 0 {
            (0, 0)
        } else {
            base.mv1
        };
        mb_ctx.set_rect_mv_list(0, mb_x, mb_y, bx, by, 2, 2, mv0, base.ref0);
        mb_ctx.set_rect_mv_list(1, mb_x, mb_y, bx, by, 2, 2, mv1, base.ref1);
    } else {
        for dy in 0..2 {
            for dx in 0..2 {
                let blk = LUMA_4X4_IDX[by + dy][bx + dx];
                let col_zero = !base.direct_zero && col_zero_at(info, mb_idx, blk);
                let mv0 = if col_zero && base.ref0 == 0 {
                    (0, 0)
                } else {
                    base.mv0
                };
                let mv1 = if col_zero && base.ref1 == 0 {
                    (0, 0)
                } else {
                    base.mv1
                };
                mb_ctx.set_rect_mv_list(0, mb_x, mb_y, bx + dx, by + dy, 1, 1, mv0, base.ref0);
                mb_ctx.set_rect_mv_list(1, mb_x, mb_y, bx + dx, by + dy, 1, 1, mv1, base.ref1);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_direct_quadrant(
    frame: &mut VideoFrame,
    info: &BSliceInfo<'_>,
    mb_ctx: &MacroblockContext,
    mb_x: usize,
    mb_y: usize,
    bx: usize,
    by: usize,
) -> Result<()> {
    let step = if info.direct_8x8_inference_flag { 2 } else { 1 };
    let px_size = step * 4;
    for dy in (0..2).step_by(step) {
        for dx in (0..2).step_by(step) {
            let x4 = (mb_x * 4 + bx + dx) as isize;
            let y4 = (mb_y * 4 + by + dy) as isize;
            let (mv0, ref0) = mb_ctx
                .get_4x4_mv_ref_list(0, x4, y4)
                .unwrap_or(((0, 0), -1));
            let (mv1, ref1) = mb_ctx
                .get_4x4_mv_ref_list(1, x4, y4)
                .unwrap_or(((0, 0), -1));
            let dir = match (ref0 >= 0, ref1 >= 0) {
                (true, false) => BPredDir::L0,
                (false, true) => BPredDir::L1,
                (true, true) | (false, false) => BPredDir::Bi,
            };
            render_b_mc(
                frame,
                info,
                mb_x * 16 + (bx + dx) * 4,
                mb_y * 16 + (by + dy) * 4,
                px_size,
                px_size,
                dir,
                ref0.max(0) as u32,
                ref1.max(0) as u32,
                mv0,
                mv1,
            )?;
        }
    }
    Ok(())
}

fn apply_direct_16x16(
    frame: &mut VideoFrame,
    info: &BSliceInfo<'_>,
    mb_ctx: &mut MacroblockContext,
    mb_idx: usize,
    mb_x: usize,
    mb_y: usize,
) -> Result<()> {
    let base = derive_spatial_direct_base(mb_ctx, info, mb_x, mb_y)?;
    for (bx, by) in [(0, 0), (2, 0), (0, 2), (2, 2)] {
        populate_direct_quadrant(info, mb_ctx, mb_idx, mb_x, mb_y, &base, bx, by);
        render_direct_quadrant(frame, info, mb_ctx, mb_x, mb_y, bx, by)?;
    }
    Ok(())
}

fn render_p_mc(
    src: &VideoFrame,
    dst: &mut VideoFrame,
    pred_weight_table: Option<&PredWeightTable>,
    ref_idx: u32,
    rect: (usize, usize, usize, usize),
    mv: (i32, i32),
) {
    let (dst_x, dst_y, bw, bh) = rect;
    if let Some(pwt) = pred_weight_table {
        if let Some(w) = pwt.l0.get(ref_idx as usize) {
            copy_mc_rect_weighted(
                src,
                dst,
                dst_x,
                dst_y,
                bw,
                bh,
                mv.0,
                mv.1,
                w,
                pwt.luma_log2_weight_denom,
                pwt.chroma_log2_weight_denom,
            );
            return;
        }
    }
    copy_mc_rect(src, dst, dst_x, dst_y, bw, bh, mv.0, mv.1);
}

#[allow(clippy::too_many_arguments)]
fn render_b_uni(
    src: &VideoFrame,
    frame: &mut VideoFrame,
    pwt_opt: Option<&PredWeightTable>,
    weighted_bipred_idc: u8,
    weights_l1: bool,
    ref_idx: u32,
    rect: (usize, usize, usize, usize),
    mv: (i32, i32),
) {
    let (dst_x, dst_y, bw, bh) = rect;
    let weighted = pwt_opt
        .filter(|_| weighted_bipred_idc == 1)
        .and_then(|pwt| {
            let list = if weights_l1 { &pwt.l1 } else { &pwt.l0 };
            list.get(ref_idx as usize).map(|w| (pwt, w))
        });
    if let Some((pwt, w)) = weighted {
        copy_mc_rect_weighted(
            src,
            frame,
            dst_x,
            dst_y,
            bw,
            bh,
            mv.0,
            mv.1,
            w,
            pwt.luma_log2_weight_denom,
            pwt.chroma_log2_weight_denom,
        );
    } else {
        copy_mc_rect(src, frame, dst_x, dst_y, bw, bh, mv.0, mv.1);
    }
}

#[allow(clippy::too_many_arguments)]
fn render_b_mc(
    frame: &mut VideoFrame,
    info: &BSliceInfo<'_>,
    dst_x: usize,
    dst_y: usize,
    bw: usize,
    bh: usize,
    dir: BPredDir,
    ref0: u32,
    ref1: u32,
    mv0: (i32, i32),
    mv1: (i32, i32),
) -> Result<()> {
    match dir {
        BPredDir::L0 => {
            let r0 = get_ref_frame(info.ref_l0, ref0, "L0")?;
            render_b_uni(
                r0,
                frame,
                info.pred_weight_table,
                info.weighted_bipred_idc,
                false,
                ref0,
                (dst_x, dst_y, bw, bh),
                mv0,
            );
        }
        BPredDir::L1 => {
            let r1 = get_ref_frame(info.ref_l1, ref1, "L1")?;
            render_b_uni(
                r1,
                frame,
                info.pred_weight_table,
                info.weighted_bipred_idc,
                true,
                ref1,
                (dst_x, dst_y, bw, bh),
                mv1,
            );
        }
        BPredDir::Bi => {
            let r0_entry = info.ref_l0.get(ref0 as usize).ok_or_else(|| {
                MediaError::InvalidData(format!(
                    "H.264 L0 reference index {ref0} out of range (len={})",
                    info.ref_l0.len()
                ))
            })?;
            let r1_entry = info.ref_l1.get(ref1 as usize).ok_or_else(|| {
                MediaError::InvalidData(format!(
                    "H.264 L1 reference index {ref1} out of range (len={})",
                    info.ref_l1.len()
                ))
            })?;
            let weighted = info
                .pred_weight_table
                .filter(|_| info.weighted_bipred_idc == 1)
                .and_then(|pwt| {
                    pwt.l0
                        .get(ref0 as usize)
                        .zip(pwt.l1.get(ref1 as usize))
                        .map(|(w0, w1)| (pwt, w0, w1))
                });
            if let Some((pwt, w0, w1)) = weighted {
                copy_mc_rect_bi_explicit(
                    &r0_entry.frame,
                    &r1_entry.frame,
                    frame,
                    dst_x,
                    dst_y,
                    bw,
                    bh,
                    mv0,
                    mv1,
                    w0,
                    w1,
                    pwt.luma_log2_weight_denom,
                    pwt.chroma_log2_weight_denom,
                );
            } else {
                let weights = if info.weighted_bipred_idc == 2 {
                    implicit_bipred_weights(info.cur_poc, r0_entry.poc, r1_entry.poc)
                } else {
                    (32, 32)
                };
                copy_mc_rect_bi(
                    &r0_entry.frame,
                    &r1_entry.frame,
                    frame,
                    dst_x,
                    dst_y,
                    bw,
                    bh,
                    mv0,
                    mv1,
                    weights,
                );
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum BPartShape {
    One16x16,
    Two16x8,
    Two8x16,
}

#[derive(Clone, Copy)]
struct BPartSpec {
    bx: usize,
    by: usize,
    bw4: usize,
    bh4: usize,
    dir: BPredDir,
}

fn build_b_parts(mb_type: u32) -> (BPartShape, [BPartSpec; 2], usize) {
    let empty = BPartSpec {
        bx: 0,
        by: 0,
        bw4: 0,
        bh4: 0,
        dir: BPredDir::L0,
    };
    match mb_type {
        1 => (
            BPartShape::One16x16,
            [
                BPartSpec {
                    bx: 0,
                    by: 0,
                    bw4: 4,
                    bh4: 4,
                    dir: BPredDir::L0,
                },
                empty,
            ],
            1,
        ),
        2 => (
            BPartShape::One16x16,
            [
                BPartSpec {
                    bx: 0,
                    by: 0,
                    bw4: 4,
                    bh4: 4,
                    dir: BPredDir::L1,
                },
                empty,
            ],
            1,
        ),
        3 => (
            BPartShape::One16x16,
            [
                BPartSpec {
                    bx: 0,
                    by: 0,
                    bw4: 4,
                    bh4: 4,
                    dir: BPredDir::Bi,
                },
                empty,
            ],
            1,
        ),
        4..=21 => {
            let (d0, d1) = B_PART_DIRS[((mb_type - 4) / 2) as usize];
            if mb_type % 2 == 0 {
                (
                    BPartShape::Two16x8,
                    [
                        BPartSpec {
                            bx: 0,
                            by: 0,
                            bw4: 4,
                            bh4: 2,
                            dir: d0,
                        },
                        BPartSpec {
                            bx: 0,
                            by: 2,
                            bw4: 4,
                            bh4: 2,
                            dir: d1,
                        },
                    ],
                    2,
                )
            } else {
                (
                    BPartShape::Two8x16,
                    [
                        BPartSpec {
                            bx: 0,
                            by: 0,
                            bw4: 2,
                            bh4: 4,
                            dir: d0,
                        },
                        BPartSpec {
                            bx: 2,
                            by: 0,
                            bw4: 2,
                            bh4: 4,
                            dir: d1,
                        },
                    ],
                    2,
                )
            }
        }
        _ => unreachable!(),
    }
}

#[allow(clippy::too_many_arguments)]
fn decode_cabac_b_inter_mb(
    cabac: &mut CabacDecoder<'_>,
    st: &mut CabacMbState,
    frame: &mut VideoFrame,
    info: &BSliceInfo<'_>,
    mb_ctx: &mut MacroblockContext,
    mb_idx: usize,
    mb_x: usize,
    mb_y: usize,
    mb_type: u32,
) -> Result<()> {
    st.mb_kind[mb_idx] = CabacMbKind::Inter;
    st.clear_inter_mb(mb_idx);
    mb_ctx.mb_is_intra[mb_idx] = false;
    mb_ctx.intra4x4_modes[mb_idx].fill(Intra4x4Mode::Dc);

    if mb_type == 22 {
        let allow_8x8 = decode_cabac_b8x8(cabac, st, frame, info, mb_ctx, mb_idx, mb_x, mb_y)?;
        return decode_cabac_inter_residual(
            cabac, st, frame, mb_ctx, mb_idx, mb_x, mb_y, allow_8x8,
        );
    }

    let (shape, parts, nparts) = build_b_parts(mb_type);
    let mut refs = [[-1_i8; 2]; 2];
    for (list, active_minus1) in [
        (0_usize, info.num_ref_idx_l0_active_minus1),
        (1_usize, info.num_ref_idx_l1_active_minus1),
    ] {
        for (p, part) in parts[..nparts].iter().enumerate() {
            let uses = if list == 0 {
                part.dir.uses_l0()
            } else {
                part.dir.uses_l1()
            };
            if uses {
                let r = decode_ref_idx_list(
                    cabac,
                    st,
                    mb_ctx,
                    list,
                    active_minus1,
                    mb_x,
                    mb_y,
                    part.bx,
                    part.by,
                )? as i8;
                refs[list][p] = r;
                mb_ctx.set_rect_mv_list(
                    list,
                    mb_x,
                    mb_y,
                    part.bx,
                    part.by,
                    part.bw4,
                    part.bh4,
                    (0, 0),
                    r,
                );
            }
        }
    }

    let mut mvs = [[(0_i32, 0_i32); 2]; 2];
    for list in [0_usize, 1_usize] {
        for (p, part) in parts[..nparts].iter().enumerate() {
            let uses = if list == 0 {
                part.dir.uses_l0()
            } else {
                part.dir.uses_l1()
            };
            if !uses {
                continue;
            }
            let cur_ref = refs[list][p];
            let (mvp_x, mvp_y) = match shape {
                BPartShape::One16x16 => {
                    mb_ctx.predict_mv_4x4_list(list, mb_x, mb_y, 0, 0, 4, cur_ref)
                }
                BPartShape::Two16x8 => mb_ctx.predict_mv_16x8_list(list, mb_x, mb_y, p, cur_ref),
                BPartShape::Two8x16 => mb_ctx.predict_mv_8x16_list(list, mb_x, mb_y, p, cur_ref),
            };
            let (dx, ax) = decode_mvd_list(cabac, st, list, mb_x, mb_y, part.bx, part.by, 0)?;
            let (dy, ay) = decode_mvd_list(cabac, st, list, mb_x, mb_y, part.bx, part.by, 1)?;
            let mv = (mvp_x + dx, mvp_y + dy);
            mvs[list][p] = mv;
            mb_ctx.set_rect_mv_list(
                list, mb_x, mb_y, part.bx, part.by, part.bw4, part.bh4, mv, cur_ref,
            );
            st.set_rect_mvd_list(list, mb_idx, part.bx, part.by, part.bw4, part.bh4, ax, ay);
        }
    }

    for (p, part) in parts[..nparts].iter().enumerate() {
        render_b_mc(
            frame,
            info,
            mb_x * 16 + part.bx * 4,
            mb_y * 16 + part.by * 4,
            part.bw4 * 4,
            part.bh4 * 4,
            part.dir,
            refs[0][p].max(0) as u32,
            refs[1][p].max(0) as u32,
            mvs[0][p],
            mvs[1][p],
        )?;
    }

    decode_cabac_inter_residual(cabac, st, frame, mb_ctx, mb_idx, mb_x, mb_y, true)
}

fn decode_b_sub_mb_type(cabac: &mut CabacDecoder<'_>, st: &mut CabacMbState) -> Result<u8> {
    if cabac.decode_decision(&mut st.ctxs[36])? == 0 {
        return Ok(0); // B_Direct_8x8
    }
    if cabac.decode_decision(&mut st.ctxs[37])? == 0 {
        return Ok(1 + cabac.decode_decision(&mut st.ctxs[39])?);
    }
    if cabac.decode_decision(&mut st.ctxs[38])? == 0 {
        let b3 = cabac.decode_decision(&mut st.ctxs[39])?;
        let b4 = cabac.decode_decision(&mut st.ctxs[39])?;
        return Ok(3 + ((b3 << 1) | b4));
    }
    if cabac.decode_decision(&mut st.ctxs[39])? == 0 {
        let b4 = cabac.decode_decision(&mut st.ctxs[39])?;
        let b5 = cabac.decode_decision(&mut st.ctxs[39])?;
        return Ok(7 + ((b4 << 1) | b5));
    }
    Ok(11 + cabac.decode_decision(&mut st.ctxs[39])?)
}

#[allow(clippy::too_many_arguments)]
fn render_b8x8_sub_mbs(
    frame: &mut VideoFrame,
    info: &BSliceInfo<'_>,
    mb_ctx: &MacroblockContext,
    mb_x: usize,
    mb_y: usize,
    sub_types: [u8; 4],
    refs: [[i8; 4]; 2],
    mvs: &[[[(i32, i32); 4]; 4]; 2],
) -> Result<()> {
    for (sub_idx, &sub_t) in sub_types.iter().enumerate() {
        let bx = (sub_idx % 2) * 2;
        let by = (sub_idx / 2) * 2;
        let spec = B_SUB_MB_SPECS[sub_t as usize];
        let Some(dir) = spec.dir else {
            render_direct_quadrant(frame, info, mb_ctx, mb_x, mb_y, bx, by)?;
            continue;
        };
        let r0 = refs[0][sub_idx].max(0) as u32;
        let r1 = refs[1][sub_idx].max(0) as u32;
        for py in 0..spec.rows {
            for px in 0..spec.cols {
                let idx = py * spec.cols + px;
                render_b_mc(
                    frame,
                    info,
                    mb_x * 16 + (bx + px * spec.pw4) * 4,
                    mb_y * 16 + (by + py * spec.ph4) * 4,
                    spec.pw4 * 4,
                    spec.ph4 * 4,
                    dir,
                    r0,
                    r1,
                    mvs[0][sub_idx][idx],
                    mvs[1][sub_idx][idx],
                )?;
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn decode_cabac_b8x8(
    cabac: &mut CabacDecoder<'_>,
    st: &mut CabacMbState,
    frame: &mut VideoFrame,
    info: &BSliceInfo<'_>,
    mb_ctx: &mut MacroblockContext,
    mb_idx: usize,
    mb_x: usize,
    mb_y: usize,
) -> Result<bool> {
    let mut sub_types = [0_u8; 4];
    for slot in &mut sub_types {
        *slot = decode_b_sub_mb_type(cabac, st)?;
    }

    if sub_types.contains(&0) {
        let base = derive_spatial_direct_base(mb_ctx, info, mb_x, mb_y)?;
        for (sub_idx, &sub_t) in sub_types.iter().enumerate() {
            if sub_t == 0 {
                let bx = (sub_idx % 2) * 2;
                let by = (sub_idx / 2) * 2;
                st.set_rect_direct_blk(mb_idx, bx, by, 2, 2, true);
                populate_direct_quadrant(info, mb_ctx, mb_idx, mb_x, mb_y, &base, bx, by);
            }
        }
    }

    let mut refs = [[-1_i8; 4]; 2];
    for (list, active_minus1) in [
        (0_usize, info.num_ref_idx_l0_active_minus1),
        (1_usize, info.num_ref_idx_l1_active_minus1),
    ] {
        for (sub_idx, &sub_t) in sub_types.iter().enumerate() {
            let Some(dir) = B_SUB_MB_SPECS[sub_t as usize].dir else {
                continue;
            };
            let uses = if list == 0 {
                dir.uses_l0()
            } else {
                dir.uses_l1()
            };
            if uses {
                let bx = (sub_idx % 2) * 2;
                let by = (sub_idx / 2) * 2;
                let r = decode_ref_idx_list(
                    cabac,
                    st,
                    mb_ctx,
                    list,
                    active_minus1,
                    mb_x,
                    mb_y,
                    bx,
                    by,
                )? as i8;
                refs[list][sub_idx] = r;
                mb_ctx.set_rect_mv_list(list, mb_x, mb_y, bx, by, 2, 2, (0, 0), r);
            }
        }
    }

    let mut mvs = [[[(0_i32, 0_i32); 4]; 4]; 2];
    for list in [0_usize, 1_usize] {
        for (sub_idx, &sub_t) in sub_types.iter().enumerate() {
            let spec = B_SUB_MB_SPECS[sub_t as usize];
            let Some(dir) = spec.dir else { continue };
            let uses = if list == 0 {
                dir.uses_l0()
            } else {
                dir.uses_l1()
            };
            if !uses {
                continue;
            }
            let bx = (sub_idx % 2) * 2;
            let by = (sub_idx / 2) * 2;
            let cur_ref = refs[list][sub_idx];
            for py in 0..spec.rows {
                for px in 0..spec.cols {
                    let sbx = bx + px * spec.pw4;
                    let sby = by + py * spec.ph4;
                    let (mvp_x, mvp_y) =
                        mb_ctx.predict_mv_4x4_list(list, mb_x, mb_y, sbx, sby, spec.pw4, cur_ref);
                    let (dx, ax) = decode_mvd_list(cabac, st, list, mb_x, mb_y, sbx, sby, 0)?;
                    let (dy, ay) = decode_mvd_list(cabac, st, list, mb_x, mb_y, sbx, sby, 1)?;
                    let mv = (mvp_x + dx, mvp_y + dy);
                    mvs[list][sub_idx][py * spec.cols + px] = mv;
                    mb_ctx.set_rect_mv_list(
                        list, mb_x, mb_y, sbx, sby, spec.pw4, spec.ph4, mv, cur_ref,
                    );
                    st.set_rect_mvd_list(list, mb_idx, sbx, sby, spec.pw4, spec.ph4, ax, ay);
                }
            }
        }
    }

    render_b8x8_sub_mbs(frame, info, mb_ctx, mb_x, mb_y, sub_types, refs, &mvs)?;
    Ok(sub_types
        .iter()
        .all(|&t| (t == 0 && info.direct_8x8_inference_flag) || (1..=3).contains(&t)))
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn decode_cabac_inter_mb(
    cabac: &mut CabacDecoder<'_>,
    st: &mut CabacMbState,
    frame: &mut VideoFrame,
    info: &PSliceInfo<'_>,
    mb_ctx: &mut MacroblockContext,
    mb_idx: usize,
    mb_x: usize,
    mb_y: usize,
) -> Result<()> {
    st.mb_kind[mb_idx] = CabacMbKind::Inter;
    st.clear_inter_mb(mb_idx);
    mb_ctx.mb_is_intra[mb_idx] = false;
    mb_ctx.intra4x4_modes[mb_idx].fill(Intra4x4Mode::Dc);

    let ref_l0_list = info.ref_l0;
    let num_ref_idx_l0_active_minus1 = info.num_ref_idx_l0_active_minus1;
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

    let mut allow_8x8 = true;
    match p_type {
        0 => {
            let ref_idx = decode_ref_idx_list(
                cabac,
                st,
                mb_ctx,
                0,
                num_ref_idx_l0_active_minus1,
                mb_x,
                mb_y,
                0,
                0,
            )?;
            let ref_l0 = get_ref_frame(ref_l0_list, ref_idx, "L0")?;
            let (mvp_x, mvp_y) = mb_ctx.predict_mv_4x4(mb_x, mb_y, 0, 0, 4, ref_idx as i8);
            let (dx, ax) = decode_mvd_list(cabac, st, 0, mb_x, mb_y, 0, 0, 0)?;
            let (dy, ay) = decode_mvd_list(cabac, st, 0, mb_x, mb_y, 0, 0, 1)?;
            let mv_x = mvp_x + dx;
            let mv_y = mvp_y + dy;
            mb_ctx.set_rect_mv_list(0, mb_x, mb_y, 0, 0, 4, 4, (mv_x, mv_y), ref_idx as i8);
            st.set_rect_mvd_list(0, mb_idx, 0, 0, 4, 4, ax, ay);
            render_p_mc(
                ref_l0,
                frame,
                info.pred_weight_table,
                ref_idx,
                (mb_x * 16, mb_y * 16, 16, 16),
                (mv_x, mv_y),
            );
        }
        1 => {
            let ref0 = decode_ref_idx_list(
                cabac,
                st,
                mb_ctx,
                0,
                num_ref_idx_l0_active_minus1,
                mb_x,
                mb_y,
                0,
                0,
            )?;
            mb_ctx.set_rect_mv_list(0, mb_x, mb_y, 0, 0, 4, 2, (0, 0), ref0 as i8);
            let ref1 = decode_ref_idx_list(
                cabac,
                st,
                mb_ctx,
                0,
                num_ref_idx_l0_active_minus1,
                mb_x,
                mb_y,
                0,
                2,
            )?;
            let r0_frame = get_ref_frame(ref_l0_list, ref0, "L0")?;
            let r1_frame = get_ref_frame(ref_l0_list, ref1, "L0")?;

            let (mvp0_x, mvp0_y) = mb_ctx.predict_mv_16x8(mb_x, mb_y, 0, ref0 as i8);
            let (dx0, ax0) = decode_mvd_list(cabac, st, 0, mb_x, mb_y, 0, 0, 0)?;
            let (dy0, ay0) = decode_mvd_list(cabac, st, 0, mb_x, mb_y, 0, 0, 1)?;
            let mv0 = (mvp0_x + dx0, mvp0_y + dy0);
            mb_ctx.set_rect_mv_list(0, mb_x, mb_y, 0, 0, 4, 2, mv0, ref0 as i8);
            st.set_rect_mvd_list(0, mb_idx, 0, 0, 4, 2, ax0, ay0);

            let (mvp1_x, mvp1_y) = mb_ctx.predict_mv_16x8(mb_x, mb_y, 1, ref1 as i8);
            let (dx1, ax1) = decode_mvd_list(cabac, st, 0, mb_x, mb_y, 0, 2, 0)?;
            let (dy1, ay1) = decode_mvd_list(cabac, st, 0, mb_x, mb_y, 0, 2, 1)?;
            let mv1 = (mvp1_x + dx1, mvp1_y + dy1);
            mb_ctx.set_rect_mv_list(0, mb_x, mb_y, 0, 2, 4, 2, mv1, ref1 as i8);
            st.set_rect_mvd_list(0, mb_idx, 0, 2, 4, 2, ax1, ay1);

            render_p_mc(
                r0_frame,
                frame,
                info.pred_weight_table,
                ref0,
                (mb_x * 16, mb_y * 16, 16, 8),
                mv0,
            );
            render_p_mc(
                r1_frame,
                frame,
                info.pred_weight_table,
                ref1,
                (mb_x * 16, mb_y * 16 + 8, 16, 8),
                mv1,
            );
        }
        2 => {
            let ref0 = decode_ref_idx_list(
                cabac,
                st,
                mb_ctx,
                0,
                num_ref_idx_l0_active_minus1,
                mb_x,
                mb_y,
                0,
                0,
            )?;
            mb_ctx.set_rect_mv_list(0, mb_x, mb_y, 0, 0, 2, 4, (0, 0), ref0 as i8);
            let ref1 = decode_ref_idx_list(
                cabac,
                st,
                mb_ctx,
                0,
                num_ref_idx_l0_active_minus1,
                mb_x,
                mb_y,
                2,
                0,
            )?;
            let r0_frame = get_ref_frame(ref_l0_list, ref0, "L0")?;
            let r1_frame = get_ref_frame(ref_l0_list, ref1, "L0")?;

            let (mvp0_x, mvp0_y) = mb_ctx.predict_mv_8x16(mb_x, mb_y, 0, ref0 as i8);
            let (dx0, ax0) = decode_mvd_list(cabac, st, 0, mb_x, mb_y, 0, 0, 0)?;
            let (dy0, ay0) = decode_mvd_list(cabac, st, 0, mb_x, mb_y, 0, 0, 1)?;
            let mv0 = (mvp0_x + dx0, mvp0_y + dy0);
            mb_ctx.set_rect_mv_list(0, mb_x, mb_y, 0, 0, 2, 4, mv0, ref0 as i8);
            st.set_rect_mvd_list(0, mb_idx, 0, 0, 2, 4, ax0, ay0);

            let (mvp1_x, mvp1_y) = mb_ctx.predict_mv_8x16(mb_x, mb_y, 1, ref1 as i8);
            let (dx1, ax1) = decode_mvd_list(cabac, st, 0, mb_x, mb_y, 2, 0, 0)?;
            let (dy1, ay1) = decode_mvd_list(cabac, st, 0, mb_x, mb_y, 2, 0, 1)?;
            let mv1 = (mvp1_x + dx1, mvp1_y + dy1);
            mb_ctx.set_rect_mv_list(0, mb_x, mb_y, 2, 0, 2, 4, mv1, ref1 as i8);
            st.set_rect_mvd_list(0, mb_idx, 2, 0, 2, 4, ax1, ay1);

            render_p_mc(
                r0_frame,
                frame,
                info.pred_weight_table,
                ref0,
                (mb_x * 16, mb_y * 16, 8, 16),
                mv0,
            );
            render_p_mc(
                r1_frame,
                frame,
                info.pred_weight_table,
                ref1,
                (mb_x * 16 + 8, mb_y * 16, 8, 16),
                mv1,
            );
        }
        _ => {
            allow_8x8 = decode_cabac_p8x8(cabac, st, info, frame, mb_ctx, mb_idx, mb_x, mb_y)?;
        }
    }

    decode_cabac_inter_residual(cabac, st, frame, mb_ctx, mb_idx, mb_x, mb_y, allow_8x8)
}

#[allow(clippy::too_many_arguments)]
fn decode_inter_luma_8x8(
    cabac: &mut CabacDecoder<'_>,
    st: &mut CabacMbState,
    frame: &mut VideoFrame,
    mb_idx: usize,
    mb_x: usize,
    mb_y: usize,
    cbp_luma: u8,
    qp: u8,
    weight_scale: &[u8; 64],
) -> Result<()> {
    for quad in 0..4_usize {
        let has_coeff = (cbp_luma & (1 << quad)) != 0;
        st.cbf_luma[mb_idx][quad * 4..quad * 4 + 4].fill(has_coeff);
        if !has_coeff {
            continue;
        }
        let mut coeffs = [0_i32; 64];
        decode_residual_block_8x8(cabac, st, &mut coeffs)?;
        dequant_8x8_scaled(&mut coeffs, qp, weight_scale);
        let mut res = [0_i32; 64];
        idct_8x8(&coeffs, &mut res);
        let y_plane = &mut frame.buffer.planes_mut()[0];
        let stride = y_plane.stride();
        let data = y_plane.data_mut();
        let x0 = mb_x * 16 + (quad % 2) * 8;
        let y0 = mb_y * 16 + (quad / 2) * 8;
        for r in 0..8 {
            for c in 0..8 {
                let idx = (y0 + r) * stride + (x0 + c);
                data[idx] = (i32::from(data[idx]) + res[r * 8 + c]).clamp(0, 255) as u8;
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn decode_cabac_inter_residual(
    cabac: &mut CabacDecoder<'_>,
    st: &mut CabacMbState,
    frame: &mut VideoFrame,
    mb_ctx: &mut MacroblockContext,
    mb_idx: usize,
    mb_x: usize,
    mb_y: usize,
    allow_8x8_dct: bool,
) -> Result<()> {
    let (cbp_luma, cbp_chroma) = decode_cbp(cabac, st, mb_x, mb_y)?;
    st.cbp_luma[mb_idx] = cbp_luma;
    st.cbp_chroma[mb_idx] = cbp_chroma;
    let use_8x8 = if st.transform_8x8_mode_flag && cbp_luma != 0 && allow_8x8_dct {
        decode_transform_size_8x8_flag(cabac, st, mb_x, mb_y)?
    } else {
        false
    };
    st.is_8x8_dct[mb_idx] = use_8x8;

    if cbp_luma != 0 || cbp_chroma != 0 {
        decode_mb_qp_delta(cabac, st, mb_ctx)?;
    } else {
        st.prev_qp_delta_nz = false;
    }
    let qp = mb_ctx.qp as u8;
    mb_ctx.mb_qps[mb_idx] = qp;

    if use_8x8 {
        decode_inter_luma_8x8(
            cabac,
            st,
            frame,
            mb_idx,
            mb_x,
            mb_y,
            cbp_luma,
            qp,
            &mb_ctx.scaling_lists.scaling_8x8[1],
        )?;
    } else {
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
                dequant_4x4_scaled(&mut coeffs, qp, false, &mb_ctx.scaling_lists.scaling_4x4[3]);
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
    info: &PSliceInfo<'_>,
    frame: &mut VideoFrame,
    mb_ctx: &mut MacroblockContext,
    mb_idx: usize,
    mb_x: usize,
    mb_y: usize,
) -> Result<bool> {
    const P_SUB_SHAPES: [(usize, usize, usize, usize); 4] =
        [(2, 2, 1, 1), (2, 1, 1, 2), (1, 2, 2, 1), (1, 1, 2, 2)];
    let ref_l0_list = info.ref_l0;
    let num_ref_idx_l0_active_minus1 = info.num_ref_idx_l0_active_minus1;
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
            let r = decode_ref_idx_list(
                cabac,
                st,
                mb_ctx,
                0,
                num_ref_idx_l0_active_minus1,
                mb_x,
                mb_y,
                bx,
                by,
            )?;
            *slot = r;
            mb_ctx.set_rect_mv_list(0, mb_x, mb_y, bx, by, 2, 2, (0, 0), r as i8);
        }
    }

    for (sub_idx, &sub_t) in sub_types.iter().enumerate() {
        let ref_idx = ref_idxs[sub_idx];
        let ref_i8 = ref_idx as i8;
        let ref_l0 = get_ref_frame(ref_l0_list, ref_idx, "L0")?;
        let bx = (sub_idx % 2) * 2;
        let by = (sub_idx / 2) * 2;
        let (pw4, ph4, cols, rows) = P_SUB_SHAPES[usize::from(sub_t.min(3))];
        for py in 0..rows {
            for px in 0..cols {
                let sbx = bx + px * pw4;
                let sby = by + py * ph4;
                let (mvp_x, mvp_y) = mb_ctx.predict_mv_4x4(mb_x, mb_y, sbx, sby, pw4, ref_i8);
                let (dx, ax) = decode_mvd_list(cabac, st, 0, mb_x, mb_y, sbx, sby, 0)?;
                let (dy, ay) = decode_mvd_list(cabac, st, 0, mb_x, mb_y, sbx, sby, 1)?;
                let mv = (mvp_x + dx, mvp_y + dy);
                mb_ctx.set_rect_mv_list(0, mb_x, mb_y, sbx, sby, pw4, ph4, mv, ref_i8);
                st.set_rect_mvd_list(0, mb_idx, sbx, sby, pw4, ph4, ax, ay);
                render_p_mc(
                    ref_l0,
                    frame,
                    info.pred_weight_table,
                    ref_idx,
                    (mb_x * 16 + sbx * 4, mb_y * 16 + sby * 4, pw4 * 4, ph4 * 4),
                    mv,
                );
            }
        }
    }
    Ok(sub_types.iter().all(|&t| t == 0))
}

#[allow(clippy::too_many_arguments)]
fn decode_ref_idx_list(
    cabac: &mut CabacDecoder<'_>,
    st: &mut CabacMbState,
    mb_ctx: &MacroblockContext,
    list: usize,
    num_ref_idx_active_minus1: u32,
    mb_x: usize,
    mb_y: usize,
    bx: usize,
    by: usize,
) -> Result<u32> {
    if num_ref_idx_active_minus1 == 0 {
        return Ok(0);
    }
    let x4 = (mb_x * 4 + bx) as isize;
    let y4 = (mb_y * 4 + by) as isize;
    let a = if st.is_direct_at_4x4(x4 - 1, y4) {
        0
    } else {
        mb_ctx
            .ref_at_4x4_list(list, x4 - 1, y4)
            .map_or(0, |r| usize::from(r > 0))
    };
    let b = if st.is_direct_at_4x4(x4, y4 - 1) {
        0
    } else {
        mb_ctx
            .ref_at_4x4_list(list, x4, y4 - 1)
            .map_or(0, |r| usize::from(r > 0))
    };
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
            return Err(MediaError::InvalidData("CABAC ref_idx overflow".to_owned()));
        }
    }
    Ok(val)
}

#[allow(clippy::too_many_arguments)]
fn decode_mvd_list(
    cabac: &mut CabacDecoder<'_>,
    st: &mut CabacMbState,
    list: usize,
    mb_x: usize,
    mb_y: usize,
    bx: usize,
    by: usize,
    comp: usize,
) -> Result<(i32, u16)> {
    let x4 = (mb_x * 4 + bx) as isize;
    let y4 = (mb_y * 4 + by) as isize;
    let sum =
        st.neighbor_mvd_list(list, x4 - 1, y4, comp) + st.neighbor_mvd_list(list, x4, y4 - 1, comp);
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

    let cat_idx = cat as usize;
    if cabac.decode_decision(&mut st.ctxs[85 + 4 * cat_idx + cbf_inc])? == 0 {
        return Ok(false);
    }
    coeffs.fill(0);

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
    mb_ctx: &MacroblockContext,
    mb_idx: usize,
    mb_x: usize,
    mb_y: usize,
    cbp_chroma: u8,
    qp: u8,
    cur_intra: bool,
) -> Result<DecodedChroma> {
    let qp_cb = mb_ctx.chroma_qp_for_plane(qp, 0);
    let qp_cr = mb_ctx.chroma_qp_for_plane(qp, 1);
    let cb_idx = if cur_intra { 1 } else { 4 };
    let cr_idx = if cur_intra { 2 } else { 5 };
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
            dequant_chroma_dc_scaled(
                &mut dc_cb,
                qp_cb,
                mb_ctx.scaling_lists.scaling_4x4[cb_idx][0],
            );
        }

        let mut tmp_cr = [0_i32; 16];
        let inc_cr = chroma_dc_cbf_inc(st, mb_x, mb_y, 1, cur_intra);
        let nz_cr = decode_residual_block(cabac, st, ResidualCat::ChromaDc, inc_cr, &mut tmp_cr)?;
        st.cbf_chroma_dc[mb_idx][1] = nz_cr;
        if nz_cr {
            dc_cr.copy_from_slice(&tmp_cr[..4]);
            dc_cr = hadamard_2x2(&dc_cr);
            dequant_chroma_dc_scaled(
                &mut dc_cr,
                qp_cr,
                mb_ctx.scaling_lists.scaling_4x4[cr_idx][0],
            );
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
                dequant_4x4_scaled(blk, qp_cb, true, &mb_ctx.scaling_lists.scaling_4x4[cb_idx]);
            }
        }
        for (i, blk) in ac_cr.iter_mut().enumerate() {
            let inc = chroma_ac_cbf_inc(st, mb_x, mb_y, 1, i, cur_intra);
            let nz = decode_residual_block(cabac, st, ResidualCat::ChromaAc, inc, blk)?;
            st.cbf_chroma_ac[mb_idx][1][i] = nz;
            if nz {
                dequant_4x4_scaled(blk, qp_cr, true, &mb_ctx.scaling_lists.scaling_4x4[cr_idx]);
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
    let chroma =
        decode_cabac_chroma_dc_ac(cabac, st, mb_ctx, mb_idx, mb_x, mb_y, cbp_chroma, qp, true)?;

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
            block[0] = dc[blk_idx];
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
    let chroma =
        decode_cabac_chroma_dc_ac(cabac, st, mb_ctx, mb_idx, mb_x, mb_y, cbp_chroma, qp, false)?;

    for (plane_idx, (dc, ac)) in [
        (1, (&chroma.dc_cb, &chroma.ac_cb)),
        (2, (&chroma.dc_cr, &chroma.ac_cr)),
    ] {
        let plane = &mut frame.buffer.planes_mut()[plane_idx];
        let stride = plane.stride();
        let data = plane.data_mut();
        for (blk_idx, &(cx, cy)) in CHROMA_4X4_POS.iter().enumerate() {
            let mut block = ac[blk_idx];
            block[0] = dc[blk_idx];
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
