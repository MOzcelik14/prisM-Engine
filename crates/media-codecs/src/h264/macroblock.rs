//! H.264 CAVLC I-slice macroblock reconstruction (`I_4x4`, `I_16x16`, `I_PCM`).
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::similar_names
)]

use media_core::{MediaError, Result};
use media_io::BitReader;
use media_video::VideoFrame;

use crate::h264::cavlc::decode_cavlc_block;
use crate::h264::dpb::DecodedPictureBuffer;
use crate::h264::intra::{
    Intra4x4Mode, Intra4x4Neighbors, Intra16x16Mode, Intra16x16Neighbors, IntraChromaMode,
    predict_intra_4x4, predict_intra_8x8_chroma_with_tl, predict_intra_16x16,
};
use crate::h264::scaling::ScalingLists;
use crate::h264::transform::{
    dequant_4x4_scaled, dequant_chroma_dc_scaled, dequant_luma_dc_scaled, hadamard_2x2,
    hadamard_4x4, idct_4x4,
};

/// ITU-T H.264 Fig. 6-14: 4x4 luma block index (`0..16`) -> pixel `(x, y)` inside a 16x16 MB.
pub(crate) const LUMA_4X4_POS: [(usize, usize); 16] = [
    (0, 0),
    (4, 0),
    (0, 4),
    (4, 4),
    (8, 0),
    (12, 0),
    (8, 4),
    (12, 4),
    (0, 8),
    (4, 8),
    (0, 12),
    (4, 12),
    (8, 8),
    (12, 8),
    (8, 12),
    (12, 12),
];

/// Reverse lookup: `(bx, by)` in `0..4` -> 4x4 block index `0..16`.
pub(crate) const LUMA_4X4_IDX: [[usize; 4]; 4] =
    [[0, 1, 4, 5], [2, 3, 6, 7], [8, 9, 12, 13], [10, 11, 14, 15]];

/// 4x4 chroma block index (`0..4`) -> pixel `(x, y)` inside an 8x8 chroma block.
pub(crate) const CHROMA_4X4_POS: [(usize, usize); 4] = [(0, 0), (4, 0), (0, 4), (4, 4)];

/// ITU-T H.264 Table 9-4: `me(v)` mapping for `coded_block_pattern` in `Intra_4x4` macroblocks.
const INTRA_4X4_CBP_MAP: [u8; 48] = [
    47, 31, 15, 0, 23, 27, 29, 30, 7, 11, 13, 14, 39, 43, 45, 46, 16, 3, 5, 10, 12, 19, 21, 26, 28,
    35, 37, 42, 44, 1, 2, 4, 8, 17, 18, 20, 24, 6, 9, 22, 25, 32, 33, 34, 36, 40, 38, 41,
];

/// Per-frame macroblock neighbor state for `nC` and `Intra_4x4` mode prediction.
#[derive(Default)]
pub struct MacroblockContext {
    pub(crate) mb_w: usize,
    nz_luma: Vec<[u8; 16]>,
    nz_cb: Vec<[u8; 4]>,
    nz_cr: Vec<[u8; 4]>,
    pub(crate) intra4x4_modes: Vec<[Intra4x4Mode; 16]>,
    /// Per-macroblock QP for deblocking.
    pub mb_qps: Vec<u8>,
    /// Whether each macroblock was intra-coded (for deblocking `bS`).
    pub mb_is_intra: Vec<bool>,
    /// Per-macroblock motion vectors `(mv_x, mv_y)` in quarter-pel units.
    pub mvs: Vec<(i32, i32)>,
    /// Per-4x4-block motion vectors in quarter-pel units for L0/L1 (`[list][mb_idx][blk]`).
    mv_grid: [Vec<[(i32, i32); 16]>; 2],
    /// Per-4x4-block L0/L1 reference index (`-1` = intra / unavailable).
    ref_grid: [Vec<[i8; 16]>; 2],
    /// `chroma_qp_index_offset` from active PPS (Cb plane).
    pub chroma_qp_index_offset: i32,
    /// `second_chroma_qp_index_offset` from active High Profile PPS (Cr plane).
    pub second_chroma_qp_index_offset: i32,
    /// Active inverse-quantization scaling matrices resolved from SPS + PPS.
    pub(crate) scaling_lists: ScalingLists,
    pub(crate) qp: i32,
}

impl MacroblockContext {
    /// Allocates context state for `mb_w * mb_h` macroblocks starting at `slice_qp`.
    pub fn new(mb_w: usize, mb_h: usize, slice_qp: i32) -> Self {
        let mut ctx = Self::default();
        ctx.prepare(mb_w, mb_h, slice_qp);
        ctx
    }

    /// Reuses existing allocations for `mb_w * mb_h` macroblocks when dimensions match.
    pub fn prepare(&mut self, mb_w: usize, mb_h: usize, slice_qp: i32) {
        let total = mb_w * mb_h;
        let init_qp = slice_qp.clamp(0, 51);
        self.mb_w = mb_w;
        self.chroma_qp_index_offset = 0;
        self.second_chroma_qp_index_offset = 0;
        self.scaling_lists = ScalingLists::flat();
        self.qp = init_qp;

        if self.mb_qps.len() == total {
            self.nz_luma.fill([0_u8; 16]);
            self.nz_cb.fill([0_u8; 4]);
            self.nz_cr.fill([0_u8; 4]);
            self.intra4x4_modes.fill([Intra4x4Mode::Dc; 16]);
            self.mb_qps.fill(init_qp as u8);
            self.mb_is_intra.fill(true);
            self.mvs.fill((0, 0));
            self.mv_grid[0].fill([(0, 0); 16]);
            self.mv_grid[1].fill([(0, 0); 16]);
            self.ref_grid[0].fill([-1_i8; 16]);
            self.ref_grid[1].fill([-1_i8; 16]);
        } else {
            self.nz_luma.resize(total, [0_u8; 16]);
            self.nz_luma.fill([0_u8; 16]);
            self.nz_cb.resize(total, [0_u8; 4]);
            self.nz_cb.fill([0_u8; 4]);
            self.nz_cr.resize(total, [0_u8; 4]);
            self.nz_cr.fill([0_u8; 4]);
            self.intra4x4_modes.resize(total, [Intra4x4Mode::Dc; 16]);
            self.intra4x4_modes.fill([Intra4x4Mode::Dc; 16]);
            self.mb_qps.resize(total, init_qp as u8);
            self.mb_qps.fill(init_qp as u8);
            self.mb_is_intra.resize(total, true);
            self.mb_is_intra.fill(true);
            self.mvs.resize(total, (0, 0));
            self.mvs.fill((0, 0));
            self.mv_grid[0].resize(total, [(0, 0); 16]);
            self.mv_grid[0].fill([(0, 0); 16]);
            self.mv_grid[1].resize(total, [(0, 0); 16]);
            self.mv_grid[1].fill([(0, 0); 16]);
            self.ref_grid[0].resize(total, [-1_i8; 16]);
            self.ref_grid[0].fill([-1_i8; 16]);
            self.ref_grid[1].resize(total, [-1_i8; 16]);
            self.ref_grid[1].fill([-1_i8; 16]);
        }
    }

    pub(crate) fn chroma_qp_for_plane(&self, qp_y: u8, plane: usize) -> u8 {
        const CHROMA_QP_TABLE: [u8; 22] = [
            29, 30, 31, 32, 32, 33, 34, 34, 35, 35, 36, 36, 37, 37, 37, 38, 38, 38, 39, 39, 39, 39,
        ];
        let offset = if plane == 0 {
            self.chroma_qp_index_offset
        } else {
            self.second_chroma_qp_index_offset
        };
        let q_pi = (i32::from(qp_y) + offset).clamp(0, 51);
        if q_pi < 30 {
            q_pi as u8
        } else {
            CHROMA_QP_TABLE[(q_pi - 30) as usize]
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn set_rect_mv(
        &mut self,
        mb_x: usize,
        mb_y: usize,
        bx: usize,
        by: usize,
        bw4: usize,
        bh4: usize,
        mv: (i32, i32),
        ref_idx: i8,
    ) {
        self.set_rect_mv_list(0, mb_x, mb_y, bx, by, bw4, bh4, mv, ref_idx);
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn set_rect_mv_list(
        &mut self,
        list: usize,
        mb_x: usize,
        mb_y: usize,
        bx: usize,
        by: usize,
        bw4: usize,
        bh4: usize,
        mv: (i32, i32),
        ref_idx: i8,
    ) {
        let mb_idx = mb_y * self.mb_w + mb_x;
        for dy in 0..bh4 {
            for dx in 0..bw4 {
                let blk = LUMA_4X4_IDX[by + dy][bx + dx];
                self.mv_grid[list][mb_idx][blk] = mv;
                self.ref_grid[list][mb_idx][blk] = ref_idx;
            }
        }
        if list == 0 {
            self.mvs[mb_idx] = mv;
        }
    }

    pub(crate) fn compute_col_zero(&self) -> Vec<[bool; 16]> {
        let total = self.mb_is_intra.len();
        let mut out = vec![[false; 16]; total];
        for (mb_idx, flags) in out.iter_mut().enumerate().take(total) {
            if self.mb_is_intra[mb_idx] {
                continue;
            }
            for (blk, slot) in flags.iter_mut().enumerate() {
                let (mv, r) = if self.ref_grid[0][mb_idx][blk] >= 0 {
                    (self.mv_grid[0][mb_idx][blk], self.ref_grid[0][mb_idx][blk])
                } else {
                    (self.mv_grid[1][mb_idx][blk], self.ref_grid[1][mb_idx][blk])
                };
                *slot = r == 0 && mv.0.abs() <= 1 && mv.1.abs() <= 1;
            }
        }
        out
    }

    pub(crate) fn ref_at_4x4_list(&self, list: usize, x4: isize, y4: isize) -> Option<i8> {
        self.get_4x4_mv_ref_list(list, x4, y4).map(|(_, r)| r)
    }

    pub(crate) fn get_4x4_mv_ref_list(
        &self,
        list: usize,
        x4: isize,
        y4: isize,
    ) -> Option<((i32, i32), i8)> {
        if x4 < 0 || y4 < 0 || x4 >= (self.mb_w * 4) as isize {
            return None;
        }
        let ux = x4 as usize;
        let uy = y4 as usize;
        let mb_idx = (uy / 4) * self.mb_w + (ux / 4);
        let blk = LUMA_4X4_IDX[uy % 4][ux % 4];
        Some((
            self.mv_grid[list][mb_idx][blk],
            self.ref_grid[list][mb_idx][blk],
        ))
    }

    pub(crate) fn neighbor_c_or_d_list(
        &self,
        list: usize,
        mb_x: usize,
        mb_y: usize,
        bx: usize,
        by: usize,
        bw4: usize,
    ) -> Option<((i32, i32), i8)> {
        let x4 = (mb_x * 4 + bx) as isize;
        let y4 = (mb_y * 4 + by) as isize;
        let cx = x4 + bw4 as isize;
        let cy = y4 - 1;
        let c_avail = if cy < 0 || cx >= (self.mb_w * 4) as isize {
            false
        } else {
            let cmb_x = (cx as usize) / 4;
            let cmb_y = (cy as usize) / 4;
            let cur_mb = mb_y * self.mb_w + mb_x;
            let c_mb = cmb_y * self.mb_w + cmb_x;
            match c_mb.cmp(&cur_mb) {
                std::cmp::Ordering::Less => true,
                std::cmp::Ordering::Equal => {
                    LUMA_4X4_IDX[(cy as usize) % 4][(cx as usize) % 4] < LUMA_4X4_IDX[by][bx]
                }
                std::cmp::Ordering::Greater => false,
            }
        };
        if c_avail {
            self.get_4x4_mv_ref_list(list, cx, cy)
        } else {
            self.get_4x4_mv_ref_list(list, x4 - 1, y4 - 1)
        }
    }

    pub(crate) fn predict_mv_4x4(
        &self,
        mb_x: usize,
        mb_y: usize,
        bx: usize,
        by: usize,
        bw4: usize,
        cur_ref: i8,
    ) -> (i32, i32) {
        self.predict_mv_4x4_list(0, mb_x, mb_y, bx, by, bw4, cur_ref)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn predict_mv_4x4_list(
        &self,
        list: usize,
        mb_x: usize,
        mb_y: usize,
        bx: usize,
        by: usize,
        bw4: usize,
        cur_ref: i8,
    ) -> (i32, i32) {
        let x4 = (mb_x * 4 + bx) as isize;
        let y4 = (mb_y * 4 + by) as isize;
        let a = self.get_4x4_mv_ref_list(list, x4 - 1, y4);
        let b = self.get_4x4_mv_ref_list(list, x4, y4 - 1);
        let c = self.neighbor_c_or_d_list(list, mb_x, mb_y, bx, by, bw4);

        if b.is_none() && c.is_none() {
            return a.map_or((0, 0), |(mv, _)| mv);
        }

        let mut match_count = 0_u8;
        let mut matched_mv = (0_i32, 0_i32);
        for n in [a, b, c].into_iter().flatten() {
            if n.1 == cur_ref {
                match_count += 1;
                matched_mv = n.0;
            }
        }
        if match_count == 1 {
            return matched_mv;
        }

        let va = a.map_or((0, 0), |(mv, _)| mv);
        let vb = b.map_or((0, 0), |(mv, _)| mv);
        let vc = c.map_or((0, 0), |(mv, _)| mv);
        (median3(va.0, vb.0, vc.0), median3(va.1, vb.1, vc.1))
    }

    pub(crate) fn predict_mv_pskip(&self, mb_x: usize, mb_y: usize) -> (i32, i32) {
        let x4 = (mb_x * 4) as isize;
        let y4 = (mb_y * 4) as isize;
        let a = self.get_4x4_mv_ref_list(0, x4 - 1, y4);
        let b = self.get_4x4_mv_ref_list(0, x4, y4 - 1);
        match (a, b) {
            (Some((mv_a, ref_a)), Some((mv_b, ref_b))) => {
                if (ref_a == 0 && mv_a == (0, 0)) || (ref_b == 0 && mv_b == (0, 0)) {
                    (0, 0)
                } else {
                    self.predict_mv_4x4_list(0, mb_x, mb_y, 0, 0, 4, 0)
                }
            }
            _ => (0, 0),
        }
    }

    pub(crate) fn predict_mv_16x8(
        &self,
        mb_x: usize,
        mb_y: usize,
        part: usize,
        cur_ref: i8,
    ) -> (i32, i32) {
        self.predict_mv_16x8_list(0, mb_x, mb_y, part, cur_ref)
    }

    pub(crate) fn predict_mv_16x8_list(
        &self,
        list: usize,
        mb_x: usize,
        mb_y: usize,
        part: usize,
        cur_ref: i8,
    ) -> (i32, i32) {
        let x4 = (mb_x * 4) as isize;
        let y4 = (mb_y * 4 + part * 2) as isize;
        if part == 0 {
            if let Some((mv_b, ref_b)) = self.get_4x4_mv_ref_list(list, x4, y4 - 1)
                && ref_b == cur_ref
            {
                return mv_b;
            }
            self.predict_mv_4x4_list(list, mb_x, mb_y, 0, 0, 4, cur_ref)
        } else {
            if let Some((mv_a, ref_a)) = self.get_4x4_mv_ref_list(list, x4 - 1, y4)
                && ref_a == cur_ref
            {
                return mv_a;
            }
            self.predict_mv_4x4_list(list, mb_x, mb_y, 0, 2, 4, cur_ref)
        }
    }

    pub(crate) fn predict_mv_8x16(
        &self,
        mb_x: usize,
        mb_y: usize,
        part: usize,
        cur_ref: i8,
    ) -> (i32, i32) {
        self.predict_mv_8x16_list(0, mb_x, mb_y, part, cur_ref)
    }

    pub(crate) fn predict_mv_8x16_list(
        &self,
        list: usize,
        mb_x: usize,
        mb_y: usize,
        part: usize,
        cur_ref: i8,
    ) -> (i32, i32) {
        let x4 = (mb_x * 4 + part * 2) as isize;
        let y4 = (mb_y * 4) as isize;
        if part == 0 {
            if let Some((mv_a, ref_a)) = self.get_4x4_mv_ref_list(list, x4 - 1, y4)
                && ref_a == cur_ref
            {
                return mv_a;
            }
            self.predict_mv_4x4_list(list, mb_x, mb_y, 0, 0, 2, cur_ref)
        } else {
            if let Some((mv_c, ref_c)) = self.neighbor_c_or_d_list(list, mb_x, mb_y, 2, 0, 2)
                && ref_c == cur_ref
            {
                return mv_c;
            }
            self.predict_mv_4x4_list(list, mb_x, mb_y, 2, 0, 2, cur_ref)
        }
    }

    fn luma_nc(&self, mb_x: usize, mb_y: usize, blk_idx: usize) -> i8 {
        let (px, py) = LUMA_4X4_POS[blk_idx];
        let bx = px / 4;
        let by = py / 4;

        let left_nz = if bx > 0 {
            Some(self.nz_luma[mb_y * self.mb_w + mb_x][LUMA_4X4_IDX[by][bx - 1]])
        } else if mb_x > 0 {
            Some(self.nz_luma[mb_y * self.mb_w + (mb_x - 1)][LUMA_4X4_IDX[by][3]])
        } else {
            None
        };

        let top_nz = if by > 0 {
            Some(self.nz_luma[mb_y * self.mb_w + mb_x][LUMA_4X4_IDX[by - 1][bx]])
        } else if mb_y > 0 {
            Some(self.nz_luma[(mb_y - 1) * self.mb_w + mb_x][LUMA_4X4_IDX[3][bx]])
        } else {
            None
        };

        combine_nc(left_nz, top_nz)
    }

    fn chroma_nc(&self, mb_x: usize, mb_y: usize, blk_idx: usize, is_cr: bool) -> i8 {
        let table = if is_cr { &self.nz_cr } else { &self.nz_cb };
        let bx = blk_idx % 2;
        let by = blk_idx / 2;

        let left_nz = if bx > 0 {
            Some(table[mb_y * self.mb_w + mb_x][by * 2])
        } else if mb_x > 0 {
            Some(table[mb_y * self.mb_w + (mb_x - 1)][by * 2 + 1])
        } else {
            None
        };

        let top_nz = if by > 0 {
            Some(table[mb_y * self.mb_w + mb_x][bx])
        } else if mb_y > 0 {
            Some(table[(mb_y - 1) * self.mb_w + mb_x][2 + bx])
        } else {
            None
        };

        combine_nc(left_nz, top_nz)
    }

    pub(crate) fn predicted_intra4x4_mode(
        &self,
        mb_x: usize,
        mb_y: usize,
        blk_idx: usize,
    ) -> Intra4x4Mode {
        let (px, py) = LUMA_4X4_POS[blk_idx];
        let bx = px / 4;
        let by = py / 4;

        let left_mode = if bx > 0 {
            Some(self.intra4x4_modes[mb_y * self.mb_w + mb_x][LUMA_4X4_IDX[by][bx - 1]])
        } else if mb_x > 0 {
            Some(self.intra4x4_modes[mb_y * self.mb_w + (mb_x - 1)][LUMA_4X4_IDX[by][3]])
        } else {
            None
        };

        let top_mode = if by > 0 {
            Some(self.intra4x4_modes[mb_y * self.mb_w + mb_x][LUMA_4X4_IDX[by - 1][bx]])
        } else if mb_y > 0 {
            Some(self.intra4x4_modes[(mb_y - 1) * self.mb_w + mb_x][LUMA_4X4_IDX[3][bx]])
        } else {
            None
        };

        match (left_mode, top_mode) {
            (Some(l), Some(t)) => intra4x4_from_u8((l as u8).min(t as u8)),
            _ => Intra4x4Mode::Dc,
        }
    }
}

fn median3(a: i32, b: i32, c: i32) -> i32 {
    a + b + c - a.min(b).min(c) - a.max(b).max(c)
}

fn combine_nc(left: Option<u8>, top: Option<u8>) -> i8 {
    match (left, top) {
        (Some(l), Some(t)) => ((u16::from(l) + u16::from(t) + 1) >> 1) as i8,
        (Some(v), None) | (None, Some(v)) => v as i8,
        (None, None) => 0,
    }
}

fn read_te(br: &mut BitReader<'_>, max: u32) -> Result<u32> {
    match max {
        0 => Ok(0),
        1 => Ok(u32::from(!br.read_bit()?)),
        _ => br.read_ue(),
    }
}

pub(crate) fn resolve_ref_l0(dpb: &DecodedPictureBuffer, ref_idx: u32) -> Result<&VideoFrame> {
    dpb.get_ref_l0(ref_idx as usize)
        .map(|r| &r.frame)
        .ok_or_else(|| {
            MediaError::InvalidData(format!("P-slice ref_idx_l0 {ref_idx} out of DPB bounds"))
        })
}

/// Decodes a CAVLC P-slice (`mb_skip_run` + `P_L0_*` / `P_8x8` + Intra MBs) into `frame`
/// using `dpb` for L0 reference pictures.
#[allow(clippy::too_many_lines)]
pub fn decode_cavlc_p_slice(
    br: &mut BitReader<'_>,
    frame: &mut VideoFrame,
    dpb: &DecodedPictureBuffer,
    num_ref_idx_l0_active_minus1: u32,
    ctx: &mut MacroblockContext,
    total_mbs: usize,
) -> Result<()> {
    let mut mb_idx = 0;
    while mb_idx < total_mbs {
        let skip_run = usize::try_from(br.read_ue()?)
            .map_err(|_| MediaError::InvalidData("mb_skip_run overflow".to_owned()))?;
        for _ in 0..skip_run {
            if mb_idx >= total_mbs {
                return Err(MediaError::InvalidData(
                    "mb_skip_run exceeds slice macroblocks".to_owned(),
                ));
            }
            let mb_x = mb_idx % ctx.mb_w;
            let mb_y = mb_idx / ctx.mb_w;
            let (mv_x, mv_y) = ctx.predict_mv_pskip(mb_x, mb_y);
            ctx.set_rect_mv(mb_x, mb_y, 0, 0, 4, 4, (mv_x, mv_y), 0);
            ctx.mb_is_intra[mb_idx] = false;
            ctx.mb_qps[mb_idx] = ctx.qp as u8;
            let ref_l0 = resolve_ref_l0(dpb, 0)?;
            copy_mc_16x16(ref_l0, frame, mb_x, mb_y, mv_x, mv_y);
            mb_idx += 1;
        }
        if mb_idx >= total_mbs {
            break;
        }

        let mb_x = mb_idx % ctx.mb_w;
        let mb_y = mb_idx / ctx.mb_w;
        let mb_type = br.read_ue()?;
        if mb_type <= 4 {
            ctx.mb_is_intra[mb_idx] = false;
            match mb_type {
                0 => {
                    // P_L0_16x16
                    let ref_idx = read_te(br, num_ref_idx_l0_active_minus1)?;
                    let ref_l0 = resolve_ref_l0(dpb, ref_idx)?;
                    let (mvp_x, mvp_y) = ctx.predict_mv_4x4(mb_x, mb_y, 0, 0, 4, ref_idx as i8);
                    let mv_x = mvp_x + br.read_se()?;
                    let mv_y = mvp_y + br.read_se()?;
                    ctx.set_rect_mv(mb_x, mb_y, 0, 0, 4, 4, (mv_x, mv_y), ref_idx as i8);
                    copy_mc_rect(ref_l0, frame, mb_x * 16, mb_y * 16, 16, 16, mv_x, mv_y);
                }
                1 => {
                    // P_L0_L0_16x8
                    let ref_idx0 = read_te(br, num_ref_idx_l0_active_minus1)?;
                    let ref_idx1 = read_te(br, num_ref_idx_l0_active_minus1)?;
                    let ref0 = resolve_ref_l0(dpb, ref_idx0)?;
                    let ref1 = resolve_ref_l0(dpb, ref_idx1)?;
                    let (mvp0_x, mvp0_y) = ctx.predict_mv_16x8(mb_x, mb_y, 0, ref_idx0 as i8);
                    let mv0_x = mvp0_x + br.read_se()?;
                    let mv0_y = mvp0_y + br.read_se()?;
                    ctx.set_rect_mv(mb_x, mb_y, 0, 0, 4, 2, (mv0_x, mv0_y), ref_idx0 as i8);
                    let (mvp1_x, mvp1_y) = ctx.predict_mv_16x8(mb_x, mb_y, 1, ref_idx1 as i8);
                    let mv1_x = mvp1_x + br.read_se()?;
                    let mv1_y = mvp1_y + br.read_se()?;
                    ctx.set_rect_mv(mb_x, mb_y, 0, 2, 4, 2, (mv1_x, mv1_y), ref_idx1 as i8);
                    copy_mc_rect(ref0, frame, mb_x * 16, mb_y * 16, 16, 8, mv0_x, mv0_y);
                    copy_mc_rect(ref1, frame, mb_x * 16, mb_y * 16 + 8, 16, 8, mv1_x, mv1_y);
                }
                2 => {
                    // P_L0_L0_8x16
                    let ref_idx0 = read_te(br, num_ref_idx_l0_active_minus1)?;
                    let ref_idx1 = read_te(br, num_ref_idx_l0_active_minus1)?;
                    let ref0 = resolve_ref_l0(dpb, ref_idx0)?;
                    let ref1 = resolve_ref_l0(dpb, ref_idx1)?;
                    let (mvp0_x, mvp0_y) = ctx.predict_mv_8x16(mb_x, mb_y, 0, ref_idx0 as i8);
                    let mv0_x = mvp0_x + br.read_se()?;
                    let mv0_y = mvp0_y + br.read_se()?;
                    ctx.set_rect_mv(mb_x, mb_y, 0, 0, 2, 4, (mv0_x, mv0_y), ref_idx0 as i8);
                    let (mvp1_x, mvp1_y) = ctx.predict_mv_8x16(mb_x, mb_y, 1, ref_idx1 as i8);
                    let mv1_x = mvp1_x + br.read_se()?;
                    let mv1_y = mvp1_y + br.read_se()?;
                    ctx.set_rect_mv(mb_x, mb_y, 2, 0, 2, 4, (mv1_x, mv1_y), ref_idx1 as i8);
                    copy_mc_rect(ref0, frame, mb_x * 16, mb_y * 16, 8, 16, mv0_x, mv0_y);
                    copy_mc_rect(ref1, frame, mb_x * 16 + 8, mb_y * 16, 8, 16, mv1_x, mv1_y);
                }
                _ => {
                    // P_8x8 (3) / P_8x8ref0 (4)
                    decode_p8x8(
                        br,
                        dpb,
                        num_ref_idx_l0_active_minus1,
                        mb_type == 3,
                        frame,
                        ctx,
                        mb_x,
                        mb_y,
                    )?;
                }
            }

            let cbp_code = usize::try_from(br.read_ue()?)
                .map_err(|_| MediaError::InvalidData("P-MB CBP overflow".to_owned()))?;
            let cbp = *INTER_CBP_MAP
                .get(cbp_code)
                .ok_or_else(|| MediaError::InvalidData(format!("invalid P-MB CBP {cbp_code}")))?;
            if cbp != 0 {
                let qp_delta = br.read_se()?;
                ctx.qp = (ctx.qp + qp_delta).clamp(0, 51);
                let qp = ctx.qp as u8;
                ctx.mb_qps[mb_idx] = qp;
                let cbp_luma = cbp & 0x0F;
                let cbp_chroma = (cbp >> 4) & 0x03;
                apply_inter_luma_residual(br, frame, ctx, mb_idx, mb_x, mb_y, cbp_luma, qp)?;
                apply_inter_chroma_residual(br, frame, ctx, mb_idx, mb_x, mb_y, cbp_chroma, qp)?;
            } else {
                ctx.mb_qps[mb_idx] = ctx.qp as u8;
            }
        } else {
            // Intra MB inside P-slice (mb_type - 5 maps to I-slice mb_type 0..=25)
            decode_cavlc_i_macroblock_with_type(br, frame, ctx, mb_idx, mb_type - 5)?;
        }
        mb_idx += 1;
    }
    Ok(())
}

/// ITU-T H.264 Table 9-4: `me(v)` mapping for Inter `coded_block_pattern`.
const INTER_CBP_MAP: [u8; 48] = [
    0, 16, 1, 2, 4, 8, 32, 3, 5, 10, 12, 15, 47, 7, 11, 13, 14, 6, 9, 31, 35, 37, 42, 44, 33, 34,
    36, 40, 39, 43, 45, 46, 17, 18, 20, 24, 19, 21, 26, 28, 23, 27, 29, 30, 22, 25, 38, 41,
];

#[allow(clippy::too_many_arguments)]
fn decode_p8x8(
    br: &mut BitReader<'_>,
    dpb: &DecodedPictureBuffer,
    num_ref_idx_l0_active_minus1: u32,
    has_ref_idx: bool,
    frame: &mut VideoFrame,
    ctx: &mut MacroblockContext,
    mb_x: usize,
    mb_y: usize,
) -> Result<()> {
    let mut sub_types = [0_u32; 4];
    for slot in &mut sub_types {
        *slot = br.read_ue()?;
    }
    let mut ref_idxs = [0_u32; 4];
    if has_ref_idx && num_ref_idx_l0_active_minus1 > 0 {
        for slot in &mut ref_idxs {
            *slot = read_te(br, num_ref_idx_l0_active_minus1)?;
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
                let (mvp_x, mvp_y) = ctx.predict_mv_4x4(mb_x, mb_y, bx, by, 2, ref_i8);
                let mv_x = mvp_x + br.read_se()?;
                let mv_y = mvp_y + br.read_se()?;
                ctx.set_rect_mv(mb_x, mb_y, bx, by, 2, 2, (mv_x, mv_y), ref_i8);
                copy_mc_rect(ref_l0, frame, sx, sy, 8, 8, mv_x, mv_y);
            }
            1 => {
                for (p, dy) in [0, 4].into_iter().enumerate() {
                    let (mvp_x, mvp_y) = ctx.predict_mv_4x4(mb_x, mb_y, bx, by + p, 2, ref_i8);
                    let mv_x = mvp_x + br.read_se()?;
                    let mv_y = mvp_y + br.read_se()?;
                    ctx.set_rect_mv(mb_x, mb_y, bx, by + p, 2, 1, (mv_x, mv_y), ref_i8);
                    copy_mc_rect(ref_l0, frame, sx, sy + dy, 8, 4, mv_x, mv_y);
                }
            }
            2 => {
                for (p, dx) in [0, 4].into_iter().enumerate() {
                    let (mvp_x, mvp_y) = ctx.predict_mv_4x4(mb_x, mb_y, bx + p, by, 1, ref_i8);
                    let mv_x = mvp_x + br.read_se()?;
                    let mv_y = mvp_y + br.read_se()?;
                    ctx.set_rect_mv(mb_x, mb_y, bx + p, by, 1, 2, (mv_x, mv_y), ref_i8);
                    copy_mc_rect(ref_l0, frame, sx + dx, sy, 4, 8, mv_x, mv_y);
                }
            }
            _ => {
                for (py, dy) in [0, 4].into_iter().enumerate() {
                    for (px, dx) in [0, 4].into_iter().enumerate() {
                        let (mvp_x, mvp_y) =
                            ctx.predict_mv_4x4(mb_x, mb_y, bx + px, by + py, 1, ref_i8);
                        let mv_x = mvp_x + br.read_se()?;
                        let mv_y = mvp_y + br.read_se()?;
                        ctx.set_rect_mv(mb_x, mb_y, bx + px, by + py, 1, 1, (mv_x, mv_y), ref_i8);
                        copy_mc_rect(ref_l0, frame, sx + dx, sy + dy, 4, 4, mv_x, mv_y);
                    }
                }
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn copy_mc_rect(
    ref_frame: &VideoFrame,
    dst: &mut VideoFrame,
    dst_x: usize,
    dst_y: usize,
    bw: usize,
    bh: usize,
    mv_x: i32,
    mv_y: i32,
) {
    let mut y_buf = [0_u8; 256];
    let y_pred = &mut y_buf[..bw * bh];
    crate::h264::inter::mc_luma_block(
        ref_frame,
        dst_x as isize,
        dst_y as isize,
        bw,
        bh,
        mv_x,
        mv_y,
        y_pred,
    );
    let y_plane = &mut dst.buffer.planes_mut()[0];
    let y_stride = y_plane.stride();
    let y_data = y_plane.data_mut();
    for r in 0..bh {
        let row = (dst_y + r) * y_stride + dst_x;
        y_data[row..row + bw].copy_from_slice(&y_pred[r * bw..(r + 1) * bw]);
    }

    let cw = bw / 2;
    let ch = bh / 2;
    let cx = dst_x / 2;
    let cy = dst_y / 2;
    let mut c_buf = [0_u8; 64];
    for plane_idx in [1_usize, 2] {
        let c_pred = &mut c_buf[..cw * ch];
        crate::h264::inter::mc_chroma_block(
            ref_frame,
            plane_idx,
            cx as isize,
            cy as isize,
            cw,
            ch,
            mv_x,
            mv_y,
            c_pred,
        );
        let c_plane = &mut dst.buffer.planes_mut()[plane_idx];
        let c_stride = c_plane.stride();
        let c_data = c_plane.data_mut();
        for r in 0..ch {
            let row = (cy + r) * c_stride + cx;
            c_data[row..row + cw].copy_from_slice(&c_pred[r * cw..(r + 1) * cw]);
        }
    }
}

/// Computes ITU-T H.264 §8.4.2.3.2 implicit weighted bi-prediction weights `(w0, w1)`
/// scaled to sum 64 (`((w0 * p0 + w1 * p1 + 32) >> 6)`).
pub(crate) fn implicit_bipred_weights(cur_poc: i32, poc0: i32, poc1: i32) -> (i32, i32) {
    let tb = (cur_poc - poc0).clamp(-128, 127);
    let td = (poc1 - poc0).clamp(-128, 127);
    if td == 0 {
        return (32, 32);
    }
    let tx = (16_384 + (td.abs() >> 1)) / td;
    let dist_scale = ((tb * tx + 32) >> 6).clamp(-1024, 1023);
    let w1 = dist_scale >> 2;
    if (-64..=128).contains(&w1) {
        (64 - w1, w1)
    } else {
        (32, 32)
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn copy_mc_rect_bi(
    ref0: &VideoFrame,
    ref1: &VideoFrame,
    dst: &mut VideoFrame,
    dst_x: usize,
    dst_y: usize,
    bw: usize,
    bh: usize,
    mv0: (i32, i32),
    mv1: (i32, i32),
    weights: (i32, i32),
) {
    let (w0, w1) = weights;
    let mut y0_buf = [0_u8; 256];
    let mut y1_buf = [0_u8; 256];
    let y0 = &mut y0_buf[..bw * bh];
    let y1 = &mut y1_buf[..bw * bh];
    crate::h264::inter::mc_luma_block(
        ref0,
        dst_x as isize,
        dst_y as isize,
        bw,
        bh,
        mv0.0,
        mv0.1,
        y0,
    );
    crate::h264::inter::mc_luma_block(
        ref1,
        dst_x as isize,
        dst_y as isize,
        bw,
        bh,
        mv1.0,
        mv1.1,
        y1,
    );
    let y_plane = &mut dst.buffer.planes_mut()[0];
    let y_stride = y_plane.stride();
    let y_data = y_plane.data_mut();
    for r in 0..bh {
        let row = (dst_y + r) * y_stride + dst_x;
        for c in 0..bw {
            let k = r * bw + c;
            let val = (w0 * i32::from(y0[k]) + w1 * i32::from(y1[k]) + 32) >> 6;
            y_data[row + c] = val.clamp(0, 255) as u8;
        }
    }

    let cw = bw / 2;
    let ch = bh / 2;
    let cx = dst_x / 2;
    let cy = dst_y / 2;
    let mut c0_buf = [0_u8; 64];
    let mut c1_buf = [0_u8; 64];
    for plane_idx in [1_usize, 2] {
        let c0 = &mut c0_buf[..cw * ch];
        let c1 = &mut c1_buf[..cw * ch];
        crate::h264::inter::mc_chroma_block(
            ref0,
            plane_idx,
            cx as isize,
            cy as isize,
            cw,
            ch,
            mv0.0,
            mv0.1,
            c0,
        );
        crate::h264::inter::mc_chroma_block(
            ref1,
            plane_idx,
            cx as isize,
            cy as isize,
            cw,
            ch,
            mv1.0,
            mv1.1,
            c1,
        );
        let c_plane = &mut dst.buffer.planes_mut()[plane_idx];
        let c_stride = c_plane.stride();
        let c_data = c_plane.data_mut();
        for r in 0..ch {
            let row = (cy + r) * c_stride + cx;
            for col in 0..cw {
                let k = r * cw + col;
                let val = (w0 * i32::from(c0[k]) + w1 * i32::from(c1[k]) + 32) >> 6;
                c_data[row + col] = val.clamp(0, 255) as u8;
            }
        }
    }
}

fn apply_explicit_uni_weight(sample: u8, weight: i32, offset: i32, denom: u8) -> u8 {
    let val = if denom >= 1 {
        ((weight * i32::from(sample) + (1 << (denom - 1))) >> denom) + offset
    } else {
        weight * i32::from(sample) + offset
    };
    val.clamp(0, 255) as u8
}

fn apply_explicit_bi_weight(p0: u8, p1: u8, w0: i32, w1: i32, o0: i32, o1: i32, denom: u8) -> u8 {
    let shift = denom + 1;
    let val =
        ((w0 * i32::from(p0) + w1 * i32::from(p1) + (1 << denom)) >> shift) + ((o0 + o1 + 1) >> 1);
    val.clamp(0, 255) as u8
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn copy_mc_rect_weighted(
    src: &VideoFrame,
    dst: &mut VideoFrame,
    dst_x: usize,
    dst_y: usize,
    bw: usize,
    bh: usize,
    mv_x: i32,
    mv_y: i32,
    w: &crate::h264::slice::RefWeight,
    luma_denom: u8,
    chroma_denom: u8,
) {
    let mut y_buf = [0_u8; 256];
    let y_pred = &mut y_buf[..bw * bh];
    crate::h264::inter::mc_luma_block(
        src,
        dst_x as isize,
        dst_y as isize,
        bw,
        bh,
        mv_x,
        mv_y,
        y_pred,
    );
    let y_plane = &mut dst.buffer.planes_mut()[0];
    let y_stride = y_plane.stride();
    let y_data = y_plane.data_mut();
    for r in 0..bh {
        let row = (dst_y + r) * y_stride + dst_x;
        for c in 0..bw {
            y_data[row + c] = apply_explicit_uni_weight(
                y_pred[r * bw + c],
                w.luma_weight,
                w.luma_offset,
                luma_denom,
            );
        }
    }

    let cw = bw / 2;
    let ch = bh / 2;
    let cx = dst_x / 2;
    let cy = dst_y / 2;
    let mut c_buf = [0_u8; 64];
    for plane_idx in [1_usize, 2] {
        let c_pred = &mut c_buf[..cw * ch];
        crate::h264::inter::mc_chroma_block(
            src,
            plane_idx,
            cx as isize,
            cy as isize,
            cw,
            ch,
            mv_x,
            mv_y,
            c_pred,
        );
        let c_plane = &mut dst.buffer.planes_mut()[plane_idx];
        let c_stride = c_plane.stride();
        let c_data = c_plane.data_mut();
        let comp = plane_idx - 1;
        for r in 0..ch {
            let row = (cy + r) * c_stride + cx;
            for col in 0..cw {
                c_data[row + col] = apply_explicit_uni_weight(
                    c_pred[r * cw + col],
                    w.chroma_weight[comp],
                    w.chroma_offset[comp],
                    chroma_denom,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn copy_mc_rect_bi_explicit(
    ref0: &VideoFrame,
    ref1: &VideoFrame,
    dst: &mut VideoFrame,
    dst_x: usize,
    dst_y: usize,
    bw: usize,
    bh: usize,
    mv0: (i32, i32),
    mv1: (i32, i32),
    w0: &crate::h264::slice::RefWeight,
    w1: &crate::h264::slice::RefWeight,
    luma_denom: u8,
    chroma_denom: u8,
) {
    let mut y0_buf = [0_u8; 256];
    let mut y1_buf = [0_u8; 256];
    let y0 = &mut y0_buf[..bw * bh];
    let y1 = &mut y1_buf[..bw * bh];
    crate::h264::inter::mc_luma_block(
        ref0,
        dst_x as isize,
        dst_y as isize,
        bw,
        bh,
        mv0.0,
        mv0.1,
        y0,
    );
    crate::h264::inter::mc_luma_block(
        ref1,
        dst_x as isize,
        dst_y as isize,
        bw,
        bh,
        mv1.0,
        mv1.1,
        y1,
    );
    let y_plane = &mut dst.buffer.planes_mut()[0];
    let y_stride = y_plane.stride();
    let y_data = y_plane.data_mut();
    for r in 0..bh {
        let row = (dst_y + r) * y_stride + dst_x;
        for c in 0..bw {
            let k = r * bw + c;
            y_data[row + c] = apply_explicit_bi_weight(
                y0[k],
                y1[k],
                w0.luma_weight,
                w1.luma_weight,
                w0.luma_offset,
                w1.luma_offset,
                luma_denom,
            );
        }
    }

    let cw = bw / 2;
    let ch = bh / 2;
    let cx = dst_x / 2;
    let cy = dst_y / 2;
    let mut c0_buf = [0_u8; 64];
    let mut c1_buf = [0_u8; 64];
    for plane_idx in [1_usize, 2] {
        let c0 = &mut c0_buf[..cw * ch];
        let c1 = &mut c1_buf[..cw * ch];
        crate::h264::inter::mc_chroma_block(
            ref0,
            plane_idx,
            cx as isize,
            cy as isize,
            cw,
            ch,
            mv0.0,
            mv0.1,
            c0,
        );
        crate::h264::inter::mc_chroma_block(
            ref1,
            plane_idx,
            cx as isize,
            cy as isize,
            cw,
            ch,
            mv1.0,
            mv1.1,
            c1,
        );
        let c_plane = &mut dst.buffer.planes_mut()[plane_idx];
        let c_stride = c_plane.stride();
        let c_data = c_plane.data_mut();
        let comp = plane_idx - 1;
        for r in 0..ch {
            let row = (cy + r) * c_stride + cx;
            for col in 0..cw {
                let k = r * cw + col;
                c_data[row + col] = apply_explicit_bi_weight(
                    c0[k],
                    c1[k],
                    w0.chroma_weight[comp],
                    w1.chroma_weight[comp],
                    w0.chroma_offset[comp],
                    w1.chroma_offset[comp],
                    chroma_denom,
                );
            }
        }
    }
}

pub(crate) fn copy_mc_16x16(
    ref_frame: &VideoFrame,
    dst: &mut VideoFrame,
    mb_x: usize,
    mb_y: usize,
    mv_x: i32,
    mv_y: i32,
) {
    let mut y_pred = [0_u8; 256];
    crate::h264::inter::mc_luma_block(
        ref_frame,
        (mb_x * 16) as isize,
        (mb_y * 16) as isize,
        16,
        16,
        mv_x,
        mv_y,
        &mut y_pred,
    );
    write_luma_16x16(dst, mb_x, mb_y, &y_pred);

    let mut u_pred = [0_u8; 64];
    crate::h264::inter::mc_chroma_block(
        ref_frame,
        1,
        (mb_x * 8) as isize,
        (mb_y * 8) as isize,
        8,
        8,
        mv_x,
        mv_y,
        &mut u_pred,
    );
    write_chroma_8x8(dst, 1, mb_x, mb_y, &u_pred);

    let mut v_pred = [0_u8; 64];
    crate::h264::inter::mc_chroma_block(
        ref_frame,
        2,
        (mb_x * 8) as isize,
        (mb_y * 8) as isize,
        8,
        8,
        mv_x,
        mv_y,
        &mut v_pred,
    );
    write_chroma_8x8(dst, 2, mb_x, mb_y, &v_pred);
}

#[allow(clippy::too_many_arguments)]
fn apply_inter_luma_residual(
    br: &mut BitReader<'_>,
    frame: &mut VideoFrame,
    ctx: &mut MacroblockContext,
    mb_idx: usize,
    mb_x: usize,
    mb_y: usize,
    cbp_luma: u8,
    qp: u8,
) -> Result<()> {
    for (blk_idx, &(bx_px, by_px)) in LUMA_4X4_POS.iter().enumerate() {
        let i8x8 = blk_idx / 4;
        if (cbp_luma & (1 << i8x8)) == 0 {
            continue;
        }
        let mut coeffs = [0_i32; 16];
        let nc = ctx.luma_nc(mb_x, mb_y, blk_idx);
        let tc = decode_cavlc_block(br, &mut coeffs, 16, nc)?;
        ctx.nz_luma[mb_idx][blk_idx] = tc;
        dequant_4x4_scaled(&mut coeffs, qp, false, &ctx.scaling_lists.scaling_4x4[3]);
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
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn apply_inter_chroma_residual(
    br: &mut BitReader<'_>,
    frame: &mut VideoFrame,
    ctx: &mut MacroblockContext,
    mb_idx: usize,
    mb_x: usize,
    mb_y: usize,
    cbp_chroma: u8,
    qp: u8,
) -> Result<()> {
    if cbp_chroma == 0 {
        return Ok(());
    }
    let qp_cb = ctx.chroma_qp_for_plane(qp, 0);
    let qp_cr = ctx.chroma_qp_for_plane(qp, 1);
    let mut dc_cb = [0_i32; 4];
    let mut dc_cr = [0_i32; 4];
    let mut tmp = [0_i32; 16];
    let _ = decode_cavlc_block(br, &mut tmp, 4, -1)?;
    dc_cb.copy_from_slice(&tmp[..4]);
    dc_cb = hadamard_2x2(&dc_cb);
    dequant_chroma_dc_scaled(&mut dc_cb, qp_cb, ctx.scaling_lists.scaling_4x4[4][0]);

    tmp = [0_i32; 16];
    let _ = decode_cavlc_block(br, &mut tmp, 4, -1)?;
    dc_cr.copy_from_slice(&tmp[..4]);
    dc_cr = hadamard_2x2(&dc_cr);
    dequant_chroma_dc_scaled(&mut dc_cr, qp_cr, ctx.scaling_lists.scaling_4x4[5][0]);

    let mut ac_cb = [[0_i32; 16]; 4];
    let mut ac_cr = [[0_i32; 16]; 4];
    if cbp_chroma >= 2 {
        for (i, blk) in ac_cb.iter_mut().enumerate() {
            let nc = ctx.chroma_nc(mb_x, mb_y, i, false);
            ctx.nz_cb[mb_idx][i] = decode_cavlc_block(br, blk, 15, nc)?;
            dequant_4x4_scaled(blk, qp_cb, true, &ctx.scaling_lists.scaling_4x4[4]);
        }
        for (i, blk) in ac_cr.iter_mut().enumerate() {
            let nc = ctx.chroma_nc(mb_x, mb_y, i, true);
            ctx.nz_cr[mb_idx][i] = decode_cavlc_block(br, blk, 15, nc)?;
            dequant_4x4_scaled(blk, qp_cr, true, &ctx.scaling_lists.scaling_4x4[5]);
        }
    }

    for (plane_idx, (dc, ac)) in [(1, (&dc_cb, &ac_cb)), (2, (&dc_cr, &ac_cr))] {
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

/// Decodes a single CAVLC I-slice macroblock (`I_4x4`, `I_16x16`, or `I_PCM`)
/// into `frame`.
pub fn decode_cavlc_i_macroblock(
    br: &mut BitReader<'_>,
    frame: &mut VideoFrame,
    ctx: &mut MacroblockContext,
    mb_idx: usize,
) -> Result<()> {
    let mb_type = br.read_ue()?;
    decode_cavlc_i_macroblock_with_type(br, frame, ctx, mb_idx, mb_type)
}

fn decode_cavlc_i_macroblock_with_type(
    br: &mut BitReader<'_>,
    frame: &mut VideoFrame,
    ctx: &mut MacroblockContext,
    mb_idx: usize,
    mb_type: u32,
) -> Result<()> {
    let mb_x = mb_idx % ctx.mb_w;
    let mb_y = mb_idx / ctx.mb_w;
    ctx.mb_is_intra[mb_idx] = true;

    let res = match mb_type {
        0 => decode_i4x4(br, frame, ctx, mb_idx, mb_x, mb_y),
        1..=24 => decode_i16x16(br, frame, ctx, mb_idx, mb_x, mb_y, mb_type),
        25 => {
            let raw = br.read_aligned_bytes(384)?;
            write_ipcm_mb(frame, mb_x, mb_y, raw);
            ctx.nz_luma[mb_idx].fill(16);
            ctx.nz_cb[mb_idx].fill(16);
            ctx.nz_cr[mb_idx].fill(16);
            ctx.intra4x4_modes[mb_idx].fill(Intra4x4Mode::Dc);
            Ok(())
        }
        other => Err(MediaError::InvalidData(format!(
            "invalid H.264 I-slice mb_type {other}"
        ))),
    };
    ctx.mb_qps[mb_idx] = ctx.qp as u8;
    res
}

fn decode_i16x16(
    br: &mut BitReader<'_>,
    frame: &mut VideoFrame,
    ctx: &mut MacroblockContext,
    mb_idx: usize,
    mb_x: usize,
    mb_y: usize,
    mb_type: u32,
) -> Result<()> {
    let offset = mb_type - 1;
    let luma_mode = match offset % 4 {
        0 => Intra16x16Mode::Vertical,
        1 => Intra16x16Mode::Horizontal,
        2 => Intra16x16Mode::Dc,
        _ => Intra16x16Mode::Plane,
    };
    let cbp_chroma = (offset / 4) % 3;
    let cbp_luma = if offset >= 12 { 15_u8 } else { 0_u8 };

    let chroma_mode = parse_chroma_mode(br.read_ue()?)?;
    let qp_delta = br.read_se()?;
    ctx.qp = (ctx.qp + qp_delta).clamp(0, 51);
    let qp = ctx.qp as u8;

    // 1. Luma 16x16 DC block
    let mut dc_coeffs = [0_i32; 16];
    let nc0 = ctx.luma_nc(mb_x, mb_y, 0);
    let _ = decode_cavlc_block(br, &mut dc_coeffs, 16, nc0)?;
    let mut dc_transformed = hadamard_4x4(&dc_coeffs);
    dequant_luma_dc_scaled(&mut dc_transformed, qp, ctx.scaling_lists.scaling_4x4[0][0]);

    // 2. Luma 16x16 prediction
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

    // 3. Luma 4x4 AC residual + spatial reconstruction
    let mut recon_y = pred_y;
    for (blk_idx, &(bx_px, by_px)) in LUMA_4X4_POS.iter().enumerate() {
        let mut ac = [0_i32; 16];
        if cbp_luma != 0 {
            let nc = ctx.luma_nc(mb_x, mb_y, blk_idx);
            let tc = decode_cavlc_block(br, &mut ac, 15, nc)?;
            ctx.nz_luma[mb_idx][blk_idx] = tc;
            dequant_4x4_scaled(&mut ac, qp, true, &ctx.scaling_lists.scaling_4x4[0]);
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

    // 4. Chroma 8x8 reconstruction
    decode_chroma_8x8(
        br,
        frame,
        ctx,
        mb_idx,
        mb_x,
        mb_y,
        cbp_chroma as u8,
        chroma_mode,
        qp,
    )
}

fn decode_i4x4(
    br: &mut BitReader<'_>,
    frame: &mut VideoFrame,
    ctx: &mut MacroblockContext,
    mb_idx: usize,
    mb_x: usize,
    mb_y: usize,
) -> Result<()> {
    let mut modes = [Intra4x4Mode::Dc; 16];
    for (blk_idx, slot) in modes.iter_mut().enumerate() {
        let mpm = ctx.predicted_intra4x4_mode(mb_x, mb_y, blk_idx);
        let mode = if br.read_bit()? {
            mpm
        } else {
            let rem = br.read_bits(3)? as u8;
            let raw = if rem < (mpm as u8) { rem } else { rem + 1 };
            intra4x4_from_u8(raw)
        };
        *slot = mode;
        ctx.intra4x4_modes[mb_idx][blk_idx] = mode;
    }

    let chroma_mode = parse_chroma_mode(br.read_ue()?)?;
    let cbp_code = usize::try_from(br.read_ue()?)
        .map_err(|_| MediaError::InvalidData("CBP code overflow".to_owned()))?;
    let cbp = *INTRA_4X4_CBP_MAP
        .get(cbp_code)
        .ok_or_else(|| MediaError::InvalidData(format!("invalid Intra_4x4 CBP {cbp_code}")))?;
    let cbp_luma = cbp & 0x0F;
    let cbp_chroma = (cbp >> 4) & 0x03;

    if cbp != 0 {
        let qp_delta = br.read_se()?;
        ctx.qp = (ctx.qp + qp_delta).clamp(0, 51);
    }
    let qp = ctx.qp as u8;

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
            let nc = ctx.luma_nc(mb_x, mb_y, blk_idx);
            let tc = decode_cavlc_block(br, &mut coeffs, 16, nc)?;
            ctx.nz_luma[mb_idx][blk_idx] = tc;
            dequant_4x4_scaled(&mut coeffs, qp, false, &ctx.scaling_lists.scaling_4x4[0]);
            idct_4x4(&coeffs, &mut res);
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

    decode_chroma_8x8(
        br,
        frame,
        ctx,
        mb_idx,
        mb_x,
        mb_y,
        cbp_chroma,
        chroma_mode,
        qp,
    )
}

#[allow(clippy::too_many_arguments)]
fn decode_chroma_8x8(
    br: &mut BitReader<'_>,
    frame: &mut VideoFrame,
    ctx: &mut MacroblockContext,
    mb_idx: usize,
    mb_x: usize,
    mb_y: usize,
    cbp_chroma: u8,
    chroma_mode: IntraChromaMode,
    qp: u8,
) -> Result<()> {
    let qp_cb = ctx.chroma_qp_for_plane(qp, 0);
    let qp_cr = ctx.chroma_qp_for_plane(qp, 1);
    let mut dc_cb = [0_i32; 4];
    let mut dc_cr = [0_i32; 4];
    if cbp_chroma >= 1 {
        let mut tmp_cb = [0_i32; 16];
        let _ = decode_cavlc_block(br, &mut tmp_cb, 4, -1)?;
        dc_cb.copy_from_slice(&tmp_cb[..4]);
        dc_cb = hadamard_2x2(&dc_cb);
        dequant_chroma_dc_scaled(&mut dc_cb, qp_cb, ctx.scaling_lists.scaling_4x4[1][0]);

        let mut tmp_cr = [0_i32; 16];
        let _ = decode_cavlc_block(br, &mut tmp_cr, 4, -1)?;
        dc_cr.copy_from_slice(&tmp_cr[..4]);
        dc_cr = hadamard_2x2(&dc_cr);
        dequant_chroma_dc_scaled(&mut dc_cr, qp_cr, ctx.scaling_lists.scaling_4x4[2][0]);
    }

    let mut ac_cb = [[0_i32; 16]; 4];
    let mut ac_cr = [[0_i32; 16]; 4];
    if cbp_chroma >= 2 {
        for (i, blk) in ac_cb.iter_mut().enumerate() {
            let nc = ctx.chroma_nc(mb_x, mb_y, i, false);
            let tc = decode_cavlc_block(br, blk, 15, nc)?;
            ctx.nz_cb[mb_idx][i] = tc;
            dequant_4x4_scaled(blk, qp_cb, true, &ctx.scaling_lists.scaling_4x4[1]);
        }
        for (i, blk) in ac_cr.iter_mut().enumerate() {
            let nc = ctx.chroma_nc(mb_x, mb_y, i, true);
            let tc = decode_cavlc_block(br, blk, 15, nc)?;
            ctx.nz_cr[mb_idx][i] = tc;
            dequant_4x4_scaled(blk, qp_cr, true, &ctx.scaling_lists.scaling_4x4[2]);
        }
    }

    for (plane_idx, (dc, ac)) in [(1, (&dc_cb, &ac_cb)), (2, (&dc_cr, &ac_cr))] {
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

pub(crate) fn parse_chroma_mode(raw: u32) -> Result<IntraChromaMode> {
    match raw {
        0 => Ok(IntraChromaMode::Dc),
        1 => Ok(IntraChromaMode::Horizontal),
        2 => Ok(IntraChromaMode::Vertical),
        3 => Ok(IntraChromaMode::Plane),
        other => Err(MediaError::InvalidData(format!(
            "invalid intra_chroma_pred_mode {other}"
        ))),
    }
}

pub(crate) const fn intra4x4_from_u8(raw: u8) -> Intra4x4Mode {
    match raw {
        0 => Intra4x4Mode::Vertical,
        1 => Intra4x4Mode::Horizontal,
        2 => Intra4x4Mode::Dc,
        3 => Intra4x4Mode::DiagonalDownLeft,
        4 => Intra4x4Mode::DiagonalDownRight,
        5 => Intra4x4Mode::VerticalRight,
        6 => Intra4x4Mode::HorizontalDown,
        7 => Intra4x4Mode::VerticalLeft,
        _ => Intra4x4Mode::HorizontalUp,
    }
}

pub(crate) fn read_16x16_neighbors(
    frame: &VideoFrame,
    mb_x: usize,
    mb_y: usize,
) -> (Option<[u8; 16]>, Option<[u8; 16]>, Option<u8>) {
    let plane = &frame.buffer.planes()[0];
    let stride = plane.stride();
    let data = plane.data();

    let top = if mb_y > 0 {
        let mut buf = [0_u8; 16];
        let start = (mb_y * 16 - 1) * stride + mb_x * 16;
        buf.copy_from_slice(&data[start..start + 16]);
        Some(buf)
    } else {
        None
    };

    let left = if mb_x > 0 {
        let mut buf = [0_u8; 16];
        for (r, slot) in buf.iter_mut().enumerate() {
            *slot = data[(mb_y * 16 + r) * stride + (mb_x * 16 - 1)];
        }
        Some(buf)
    } else {
        None
    };

    let tl = if mb_x > 0 && mb_y > 0 {
        Some(data[(mb_y * 16 - 1) * stride + (mb_x * 16 - 1)])
    } else {
        None
    };

    (top, left, tl)
}

type FourByFourNeighbors = (
    Option<[u8; 4]>,
    Option<[u8; 4]>,
    Option<[u8; 4]>,
    Option<u8>,
);

pub(crate) fn read_4x4_neighbors(
    frame: &VideoFrame,
    x0: usize,
    y0: usize,
    blk_idx: usize,
) -> FourByFourNeighbors {
    let plane = &frame.buffer.planes()[0];
    let stride = plane.stride();
    let data = plane.data();

    let top = if y0 > 0 {
        let mut buf = [0_u8; 4];
        let start = (y0 - 1) * stride + x0;
        buf.copy_from_slice(&data[start..start + 4]);
        Some(buf)
    } else {
        None
    };

    // In 4x4 luma scan order, blocks 3, 7, 11, 13, 15 are decoded before their top-right neighbor.
    let tr_available = !matches!(blk_idx, 3 | 7 | 11 | 13 | 15);
    let top_right = if tr_available && y0 > 0 && x0 + 8 <= plane.row_bytes() {
        let mut buf = [0_u8; 4];
        let start = (y0 - 1) * stride + x0 + 4;
        buf.copy_from_slice(&data[start..start + 4]);
        Some(buf)
    } else {
        None
    };

    let left = if x0 > 0 {
        let mut buf = [0_u8; 4];
        for (r, slot) in buf.iter_mut().enumerate() {
            *slot = data[(y0 + r) * stride + (x0 - 1)];
        }
        Some(buf)
    } else {
        None
    };

    let tl = if x0 > 0 && y0 > 0 {
        Some(data[(y0 - 1) * stride + (x0 - 1)])
    } else {
        None
    };

    (top, top_right, left, tl)
}

pub(crate) fn read_chroma_neighbors(
    frame: &VideoFrame,
    plane_idx: usize,
    mb_x: usize,
    mb_y: usize,
) -> (Option<[u8; 8]>, Option<[u8; 8]>, Option<u8>) {
    let plane = &frame.buffer.planes()[plane_idx];
    let stride = plane.stride();
    let data = plane.data();

    let top = if mb_y > 0 {
        let mut buf = [0_u8; 8];
        let start = (mb_y * 8 - 1) * stride + mb_x * 8;
        buf.copy_from_slice(&data[start..start + 8]);
        Some(buf)
    } else {
        None
    };

    let left = if mb_x > 0 {
        let mut buf = [0_u8; 8];
        for (r, slot) in buf.iter_mut().enumerate() {
            *slot = data[(mb_y * 8 + r) * stride + (mb_x * 8 - 1)];
        }
        Some(buf)
    } else {
        None
    };

    let tl = if mb_x > 0 && mb_y > 0 {
        Some(data[(mb_y * 8 - 1) * stride + (mb_x * 8 - 1)])
    } else {
        None
    };

    (top, left, tl)
}

pub(crate) fn write_luma_16x16(frame: &mut VideoFrame, mb_x: usize, mb_y: usize, src: &[u8; 256]) {
    let plane = &mut frame.buffer.planes_mut()[0];
    let stride = plane.stride();
    let data = plane.data_mut();
    for row in 0..16 {
        let dst = (mb_y * 16 + row) * stride + mb_x * 16;
        data[dst..dst + 16].copy_from_slice(&src[row * 16..(row + 1) * 16]);
    }
}

pub(crate) fn write_chroma_8x8(
    frame: &mut VideoFrame,
    plane_idx: usize,
    mb_x: usize,
    mb_y: usize,
    src: &[u8; 64],
) {
    let plane = &mut frame.buffer.planes_mut()[plane_idx];
    let stride = plane.stride();
    let data = plane.data_mut();
    for row in 0..8 {
        let dst = (mb_y * 8 + row) * stride + mb_x * 8;
        data[dst..dst + 8].copy_from_slice(&src[row * 8..(row + 1) * 8]);
    }
}

pub(crate) fn write_ipcm_mb(frame: &mut VideoFrame, mb_x: usize, mb_y: usize, raw: &[u8]) {
    let planes = frame.buffer.planes_mut();

    let y_stride = planes[0].stride();
    let y_data = planes[0].data_mut();
    for row in 0..16 {
        let dst = (mb_y * 16 + row) * y_stride + mb_x * 16;
        y_data[dst..dst + 16].copy_from_slice(&raw[row * 16..(row + 1) * 16]);
    }

    let u_stride = planes[1].stride();
    let u_data = planes[1].data_mut();
    for row in 0..8 {
        let dst = (mb_y * 8 + row) * u_stride + mb_x * 8;
        u_data[dst..dst + 8].copy_from_slice(&raw[256 + row * 8..256 + (row + 1) * 8]);
    }

    let v_stride = planes[2].stride();
    let v_data = planes[2].data_mut();
    for row in 0..8 {
        let dst = (mb_y * 8 + row) * v_stride + mb_x * 8;
        v_data[dst..dst + 8].copy_from_slice(&raw[320 + row * 8..320 + (row + 1) * 8]);
    }
}

pub(crate) type EightByEightNeighbors = (
    Option<[u8; 8]>,
    Option<[u8; 8]>,
    Option<[u8; 8]>,
    Option<u8>,
);

pub(crate) fn read_8x8_neighbors(
    frame: &VideoFrame,
    mb_w: usize,
    mb_x: usize,
    mb_y: usize,
    quad_idx: usize,
) -> EightByEightNeighbors {
    let x0 = mb_x * 16 + (quad_idx % 2) * 8;
    let y0 = mb_y * 16 + (quad_idx / 2) * 8;
    let plane = &frame.buffer.planes()[0];
    let stride = plane.stride();
    let data = plane.data();

    let top = if y0 > 0 {
        let mut buf = [0_u8; 8];
        let start = (y0 - 1) * stride + x0;
        buf.copy_from_slice(&data[start..start + 8]);
        Some(buf)
    } else {
        None
    };

    let tr_avail = match quad_idx {
        0 => mb_y > 0,
        1 => mb_y > 0 && mb_x + 1 < mb_w,
        2 => true,
        _ => false,
    };
    let top_right = if tr_avail && y0 > 0 && x0 + 16 <= mb_w * 16 {
        let mut buf = [0_u8; 8];
        let start = (y0 - 1) * stride + x0 + 8;
        buf.copy_from_slice(&data[start..start + 8]);
        Some(buf)
    } else {
        None
    };

    let left = if x0 > 0 {
        let mut buf = [0_u8; 8];
        for (r, slot) in buf.iter_mut().enumerate() {
            *slot = data[(y0 + r) * stride + (x0 - 1)];
        }
        Some(buf)
    } else {
        None
    };

    let tl = if x0 > 0 && y0 > 0 {
        Some(data[(y0 - 1) * stride + (x0 - 1)])
    } else {
        None
    };

    (top, top_right, left, tl)
}
