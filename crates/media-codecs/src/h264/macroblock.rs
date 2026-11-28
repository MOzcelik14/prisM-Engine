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
use crate::h264::intra::{
    Intra4x4Mode, Intra4x4Neighbors, Intra16x16Mode, Intra16x16Neighbors, IntraChromaMode,
    predict_intra_4x4, predict_intra_8x8_chroma, predict_intra_16x16,
};
use crate::h264::transform::{dequant_4x4, hadamard_2x2, hadamard_4x4, idct_4x4};

/// ITU-T H.264 Fig. 6-14: 4x4 luma block index (`0..16`) -> pixel `(x, y)` inside a 16x16 MB.
const LUMA_4X4_POS: [(usize, usize); 16] = [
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
const LUMA_4X4_IDX: [[usize; 4]; 4] =
    [[0, 1, 4, 5], [2, 3, 6, 7], [8, 9, 12, 13], [10, 11, 14, 15]];

/// 4x4 chroma block index (`0..4`) -> pixel `(x, y)` inside an 8x8 chroma block.
const CHROMA_4X4_POS: [(usize, usize); 4] = [(0, 0), (4, 0), (0, 4), (4, 4)];

/// ITU-T H.264 Table 9-4: `me(v)` mapping for `coded_block_pattern` in `Intra_4x4` macroblocks.
const INTRA_4X4_CBP_MAP: [u8; 48] = [
    47, 31, 15, 0, 23, 27, 29, 30, 7, 11, 13, 14, 39, 43, 45, 46, 16, 3, 5, 10, 12, 19, 21, 26, 28,
    35, 37, 42, 44, 1, 2, 4, 8, 17, 18, 20, 24, 6, 9, 22, 25, 32, 33, 34, 36, 40, 38, 41,
];

/// Per-frame macroblock neighbor state for `nC` and `Intra_4x4` mode prediction.
pub struct MacroblockContext {
    mb_w: usize,
    nz_luma: Vec<[u8; 16]>,
    nz_cb: Vec<[u8; 4]>,
    nz_cr: Vec<[u8; 4]>,
    intra4x4_modes: Vec<[Intra4x4Mode; 16]>,
    /// Per-macroblock QP for deblocking.
    pub mb_qps: Vec<u8>,
    /// Whether each macroblock was intra-coded (for deblocking `bS`).
    pub mb_is_intra: Vec<bool>,
    /// Per-macroblock motion vectors `(mv_x, mv_y)` in quarter-pel units.
    pub mvs: Vec<(i32, i32)>,
    qp: i32,
}

impl MacroblockContext {
    /// Allocates context state for `mb_w * mb_h` macroblocks starting at `slice_qp`.
    pub fn new(mb_w: usize, mb_h: usize, slice_qp: i32) -> Self {
        let total = mb_w * mb_h;
        let init_qp = slice_qp.clamp(0, 51);
        Self {
            mb_w,
            nz_luma: vec![[0_u8; 16]; total],
            nz_cb: vec![[0_u8; 4]; total],
            nz_cr: vec![[0_u8; 4]; total],
            intra4x4_modes: vec![[Intra4x4Mode::Dc; 16]; total],
            mb_qps: vec![init_qp as u8; total],
            mb_is_intra: vec![true; total],
            mvs: vec![(0, 0); total],
            qp: init_qp,
        }
    }

    fn predict_mv(&self, mb_x: usize, mb_y: usize) -> (i32, i32) {
        let a = if mb_x > 0 {
            Some(self.mvs[mb_y * self.mb_w + (mb_x - 1)])
        } else {
            None
        };
        let b = if mb_y > 0 {
            Some(self.mvs[(mb_y - 1) * self.mb_w + mb_x])
        } else {
            None
        };
        let c = if mb_y > 0 && mb_x + 1 < self.mb_w {
            Some(self.mvs[(mb_y - 1) * self.mb_w + (mb_x + 1)])
        } else if mb_y > 0 && mb_x > 0 {
            Some(self.mvs[(mb_y - 1) * self.mb_w + (mb_x - 1)])
        } else {
            None
        };
        match (a, b, c) {
            (Some(va), Some(vb), Some(vc)) => {
                (median3(va.0, vb.0, vc.0), median3(va.1, vb.1, vc.1))
            }
            (Some(va), None, None) => va,
            (None, Some(vb), None) => vb,
            _ => (0, 0),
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

    fn predicted_intra4x4_mode(&self, mb_x: usize, mb_y: usize, blk_idx: usize) -> Intra4x4Mode {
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

/// Decodes a CAVLC P-slice (`mb_skip_run` + `P_L0_16x16` + Intra MBs) into `frame`
/// using `ref_l0` as the reference picture.
pub fn decode_cavlc_p_slice(
    br: &mut BitReader<'_>,
    frame: &mut VideoFrame,
    ref_l0: &VideoFrame,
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
            let (mv_x, mv_y) = ctx.predict_mv(mb_x, mb_y);
            ctx.mvs[mb_idx] = (mv_x, mv_y);
            ctx.mb_is_intra[mb_idx] = false;
            ctx.mb_qps[mb_idx] = ctx.qp as u8;
            copy_mc_16x16(ref_l0, frame, mb_x, mb_y, mv_x, mv_y);
            mb_idx += 1;
        }
        if mb_idx >= total_mbs {
            break;
        }

        let mb_x = mb_idx % ctx.mb_w;
        let mb_y = mb_idx / ctx.mb_w;
        let mb_type = br.read_ue()?;
        if mb_type == 0 {
            // P_L0_16x16
            let (mvp_x, mvp_y) = ctx.predict_mv(mb_x, mb_y);
            let mvd_x = br.read_se()?;
            let mvd_y = br.read_se()?;
            let mv_x = mvp_x + mvd_x;
            let mv_y = mvp_y + mvd_y;
            ctx.mvs[mb_idx] = (mv_x, mv_y);
            ctx.mb_is_intra[mb_idx] = false;
            copy_mc_16x16(ref_l0, frame, mb_x, mb_y, mv_x, mv_y);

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
        } else if mb_type >= 5 {
            // Intra MB inside P-slice (mb_type - 5 maps to I-slice mb_type 0..=25)
            decode_cavlc_i_macroblock_with_type(br, frame, ctx, mb_idx, mb_type - 5)?;
        } else {
            return Err(MediaError::UnsupportedFormat(format!(
                "P-slice sub-partition mb_type {mb_type} not yet supported"
            )));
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

fn copy_mc_16x16(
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
    let mut dc_cb = [0_i32; 4];
    let mut dc_cr = [0_i32; 4];
    let mut tmp = [0_i32; 16];
    let _ = decode_cavlc_block(br, &mut tmp, 4, -1)?;
    dc_cb.copy_from_slice(&tmp[..4]);
    dc_cb = hadamard_2x2(&dc_cb);

    let _ = decode_cavlc_block(br, &mut tmp, 4, -1)?;
    dc_cr.copy_from_slice(&tmp[..4]);
    dc_cr = hadamard_2x2(&dc_cr);

    let mut ac_cb = [[0_i32; 16]; 4];
    let mut ac_cr = [[0_i32; 16]; 4];
    if cbp_chroma >= 2 {
        for (i, blk) in ac_cb.iter_mut().enumerate() {
            let nc = ctx.chroma_nc(mb_x, mb_y, i, false);
            ctx.nz_cb[mb_idx][i] = decode_cavlc_block(br, blk, 15, nc)?;
            dequant_4x4(blk, qp, true);
        }
        for (i, blk) in ac_cr.iter_mut().enumerate() {
            let nc = ctx.chroma_nc(mb_x, mb_y, i, true);
            ctx.nz_cr[mb_idx][i] = decode_cavlc_block(br, blk, 15, nc)?;
            dequant_4x4(blk, qp, true);
        }
    }

    for (plane_idx, (dc, ac)) in [(1, (&dc_cb, &ac_cb)), (2, (&dc_cr, &ac_cr))] {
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
    for val in &mut dc_transformed {
        *val >>= 2;
    }
    dequant_4x4(&mut dc_transformed, qp, false);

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
    for blk_idx in 0..16 {
        let mut ac = [0_i32; 16];
        if cbp_luma != 0 {
            let nc = ctx.luma_nc(mb_x, mb_y, blk_idx);
            let tc = decode_cavlc_block(br, &mut ac, 15, nc)?;
            ctx.nz_luma[mb_idx][blk_idx] = tc;
            dequant_4x4(&mut ac, qp, true);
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

        let (top_buf, tr_buf, left_buf, tl) = read_4x4_neighbors(frame, x0, y0);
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
            dequant_4x4(&mut coeffs, qp, false);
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
    let mut dc_cb = [0_i32; 4];
    let mut dc_cr = [0_i32; 4];
    if cbp_chroma >= 1 {
        let mut tmp_cb = [0_i32; 16];
        let _ = decode_cavlc_block(br, &mut tmp_cb, 4, -1)?;
        dc_cb.copy_from_slice(&tmp_cb[..4]);
        dc_cb = hadamard_2x2(&dc_cb);

        let mut tmp_cr = [0_i32; 16];
        let _ = decode_cavlc_block(br, &mut tmp_cr, 4, -1)?;
        dc_cr.copy_from_slice(&tmp_cr[..4]);
        dc_cr = hadamard_2x2(&dc_cr);
    }

    let mut ac_cb = [[0_i32; 16]; 4];
    let mut ac_cr = [[0_i32; 16]; 4];
    if cbp_chroma >= 2 {
        for (i, blk) in ac_cb.iter_mut().enumerate() {
            let nc = ctx.chroma_nc(mb_x, mb_y, i, false);
            let tc = decode_cavlc_block(br, blk, 15, nc)?;
            ctx.nz_cb[mb_idx][i] = tc;
            dequant_4x4(blk, qp, true);
        }
        for (i, blk) in ac_cr.iter_mut().enumerate() {
            let nc = ctx.chroma_nc(mb_x, mb_y, i, true);
            let tc = decode_cavlc_block(br, blk, 15, nc)?;
            ctx.nz_cr[mb_idx][i] = tc;
            dequant_4x4(blk, qp, true);
        }
    }

    for (plane_idx, (dc, ac)) in [(1, (&dc_cb, &ac_cb)), (2, (&dc_cr, &ac_cr))] {
        let (top_buf, left_buf) = read_chroma_neighbors(frame, plane_idx, mb_x, mb_y);
        let mut pred = [0_u8; 64];
        predict_intra_8x8_chroma(chroma_mode, top_buf.as_ref(), left_buf.as_ref(), &mut pred);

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

fn parse_chroma_mode(raw: u32) -> Result<IntraChromaMode> {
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

const fn intra4x4_from_u8(raw: u8) -> Intra4x4Mode {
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

fn read_16x16_neighbors(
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

fn read_4x4_neighbors(frame: &VideoFrame, x0: usize, y0: usize) -> FourByFourNeighbors {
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

    let top_right = if y0 > 0 && x0 + 8 <= plane.row_bytes() {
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

fn read_chroma_neighbors(
    frame: &VideoFrame,
    plane_idx: usize,
    mb_x: usize,
    mb_y: usize,
) -> (Option<[u8; 8]>, Option<[u8; 8]>) {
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

    (top, left)
}

fn write_luma_16x16(frame: &mut VideoFrame, mb_x: usize, mb_y: usize, src: &[u8; 256]) {
    let plane = &mut frame.buffer.planes_mut()[0];
    let stride = plane.stride();
    let data = plane.data_mut();
    for row in 0..16 {
        let dst = (mb_y * 16 + row) * stride + mb_x * 16;
        data[dst..dst + 16].copy_from_slice(&src[row * 16..(row + 1) * 16]);
    }
}

fn write_chroma_8x8(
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

fn write_ipcm_mb(frame: &mut VideoFrame, mb_x: usize, mb_y: usize, raw: &[u8]) {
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
