//! H.264 Slice Header parser (ITU-T H.264 §7.3.3).

use media_core::{MediaError, Result};
use media_io::BitReader;

use crate::h264::nal::NalUnitType;
use crate::h264::pps::PictureParameterSet;
use crate::h264::sps::SequenceParameterSet;

/// Coded slice type (ITU-T H.264 Table 7-6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SliceType {
    /// P slice (predictive).
    P,
    /// B slice (bi-predictive).
    B,
    /// I slice (intra).
    I,
    /// SP slice (switching P).
    Sp,
    /// SI slice (switching I).
    Si,
}

impl SliceType {
    /// Parses `slice_type` (`0..=9`).
    pub fn from_raw(raw: u32) -> Result<Self> {
        match raw % 5 {
            0 => Ok(Self::P),
            1 => Ok(Self::B),
            2 => Ok(Self::I),
            3 => Ok(Self::Sp),
            4 => Ok(Self::Si),
            _ => unreachable!(),
        }
    }
}

/// Explicit prediction weight parameters for a single reference index (ITU-T H.264 §7.3.3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefWeight {
    /// Luma weighting multiplier (`1 << luma_log2_weight_denom` when default).
    pub luma_weight: i32,
    /// Luma additive offset (`0` when default).
    pub luma_offset: i32,
    /// Chroma weighting multipliers `[Cb, Cr]`.
    pub chroma_weight: [i32; 2],
    /// Chroma additive offsets `[Cb, Cr]`.
    pub chroma_offset: [i32; 2],
}

/// Explicit `pred_weight_table()` parameters parsed from a P or B slice header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PredWeightTable {
    /// `luma_log2_weight_denom` (`0..=7`).
    pub luma_log2_weight_denom: u8,
    /// `chroma_log2_weight_denom` (`0..=7`).
    pub chroma_log2_weight_denom: u8,
    /// Explicit weights for L0 references (`0..=num_ref_idx_l0_active_minus1`).
    pub l0: Vec<RefWeight>,
    /// Explicit weights for L1 references (`0..=num_ref_idx_l1_active_minus1` in B slices).
    pub l1: Vec<RefWeight>,
}

/// Memory management control operation parsed from `dec_ref_pic_marking()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MmcoOp {
    /// `memory_management_control_operation == 1`: mark a short-term reference picture as unused.
    MarkShortTermUnused {
        /// `difference_of_pic_nums_minus1`.
        difference_of_pic_nums_minus1: u32,
    },
    /// `memory_management_control_operation == 5`: mark all reference pictures as unused.
    ResetAll,
    /// Other MMCO operation (`2`, `3`, `4`, `6`) not yet tracked in DPB.
    Other(u32),
}

/// Parsed H.264 slice header prefix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SliceHeader {
    /// `first_mb_in_slice`.
    pub first_mb_in_slice: u32,
    /// Slice coding type.
    pub slice_type: SliceType,
    /// `pic_parameter_set_id`.
    pub pps_id: u32,
    /// `frame_num`.
    pub frame_num: u32,
    /// `idr_pic_id` (present for IDR slices).
    pub idr_pic_id: Option<u32>,
    /// `pic_order_cnt_lsb` (present when `pic_order_cnt_type == 0`).
    pub pic_order_cnt_lsb: Option<u32>,
    /// `slice_qp_delta` (`0` when parsed with header-only [`SliceHeader::parse`]).
    pub slice_qp_delta: i32,
    /// `num_ref_idx_l0_active_minus1` (defaulting to PPS `num_ref_idx_l0_default_active_minus1`).
    pub num_ref_idx_l0_active_minus1: u32,
    /// `num_ref_idx_l1_active_minus1` (defaulting to PPS `num_ref_idx_l1_default_active_minus1`).
    pub num_ref_idx_l1_active_minus1: u32,
    /// `direct_spatial_mv_pred_flag` (present in B slices; `true` by default).
    pub direct_spatial_mv_pred_flag: bool,
    /// `ref_pic_list_modification` entries `(idc, val)` for L0.
    pub ref_pic_list_mod_l0: Vec<(u32, u32)>,
    /// `ref_pic_list_modification` entries `(idc, val)` for L1.
    pub ref_pic_list_mod_l1: Vec<(u32, u32)>,
    /// `pred_weight_table` parameters when explicit weighted prediction is active.
    pub pred_weight_table: Option<PredWeightTable>,
    /// `cabac_init_idc` (`0..=2`, present in P/B CABAC slices; `0` otherwise).
    pub cabac_init_idc: u8,
    /// `dec_ref_pic_marking()` memory management control operations.
    pub mmco_ops: Vec<MmcoOp>,
    /// `disable_deblocking_filter_idc` (`0` = enabled, `1` = disabled).
    pub disable_deblocking_filter_idc: u32,
}

impl SliceHeader {
    /// Parses the leading fields of a slice header from an unescaped RBSP `BitReader`.
    pub fn parse(
        br: &mut BitReader<'_>,
        unit_type: NalUnitType,
        sps: &SequenceParameterSet,
        pps: &PictureParameterSet,
    ) -> Result<Self> {
        let first_mb_in_slice = br.read_ue()?;
        let raw_slice_type = br.read_ue()?;
        if raw_slice_type > 9 {
            return Err(MediaError::InvalidData(format!(
                "invalid H.264 slice_type {raw_slice_type}"
            )));
        }
        let slice_type = SliceType::from_raw(raw_slice_type)?;
        let pps_id = br.read_ue()?;
        if pps_id != pps.id {
            return Err(MediaError::InvalidData(format!(
                "slice pps_id {pps_id} does not match active PPS {}",
                pps.id
            )));
        }

        let frame_num_bits = u8::try_from(sps.log2_max_frame_num_minus4 + 4)
            .map_err(|_| MediaError::InvalidData("frame_num_bits overflow".to_owned()))?;
        let frame_num = br.read_bits(frame_num_bits)?;

        if !sps.frame_mbs_only_flag && br.read_bit()? {
            let _bottom_field_flag = br.read_bit()?;
        }

        let idr_pic_id = if unit_type == NalUnitType::SliceIdr {
            Some(br.read_ue()?)
        } else {
            None
        };

        let pic_order_cnt_lsb = if sps.pic_order_cnt_type == 0 {
            let poc_bits = u8::try_from(sps.log2_max_pic_order_cnt_lsb_minus4 + 4)
                .map_err(|_| MediaError::InvalidData("poc_bits overflow".to_owned()))?;
            Some(br.read_bits(poc_bits)?)
        } else {
            None
        };

        Ok(Self {
            first_mb_in_slice,
            slice_type,
            pps_id,
            frame_num,
            idr_pic_id,
            pic_order_cnt_lsb,
            slice_qp_delta: 0,
            num_ref_idx_l0_active_minus1: pps.num_ref_idx_l0_default_active_minus1,
            num_ref_idx_l1_active_minus1: pps.num_ref_idx_l1_default_active_minus1,
            direct_spatial_mv_pred_flag: true,
            ref_pic_list_mod_l0: Vec::new(),
            ref_pic_list_mod_l1: Vec::new(),
            pred_weight_table: None,
            cabac_init_idc: 0,
            mmco_ops: Vec::new(),
            disable_deblocking_filter_idc: 0,
        })
    }

    /// Parses the complete slice header including `dec_ref_pic_marking`, `slice_qp_delta`,
    /// and deblocking filter parameters so macroblock decoding can begin immediately.
    pub fn parse_full(
        br: &mut BitReader<'_>,
        unit_type: NalUnitType,
        nal_ref_idc: u8,
        sps: &SequenceParameterSet,
        pps: &PictureParameterSet,
    ) -> Result<Self> {
        let mut hdr = Self::parse(br, unit_type, sps, pps)?;

        if sps.pic_order_cnt_type == 0 && pps.pic_order_present_flag {
            let _delta_pic_order_cnt_bottom = br.read_se()?;
        }
        if sps.pic_order_cnt_type == 1 && pps.pic_order_present_flag {
            let _delta_poc_0 = br.read_se()?;
            let _delta_poc_1 = br.read_se()?;
        }
        if pps.redundant_pic_cnt_present_flag {
            let _redundant_pic_cnt = br.read_ue()?;
        }

        if hdr.slice_type == SliceType::B {
            hdr.direct_spatial_mv_pred_flag = br.read_bit()?;
        }

        if matches!(hdr.slice_type, SliceType::P | SliceType::Sp | SliceType::B) {
            let num_ref_idx_active_override_flag = br.read_bit()?;
            if num_ref_idx_active_override_flag {
                hdr.num_ref_idx_l0_active_minus1 = br.read_ue()?;
                if hdr.slice_type == SliceType::B {
                    hdr.num_ref_idx_l1_active_minus1 = br.read_ue()?;
                }
            }
        }

        // ref_pic_list_modification()
        if !matches!(hdr.slice_type, SliceType::I | SliceType::Si) && br.read_bit()? {
            loop {
                let idc = br.read_ue()?;
                if idc == 3 {
                    break;
                }
                let val = br.read_ue()?;
                hdr.ref_pic_list_mod_l0.push((idc, val));
            }
        }
        if hdr.slice_type == SliceType::B && br.read_bit()? {
            loop {
                let idc = br.read_ue()?;
                if idc == 3 {
                    break;
                }
                let val = br.read_ue()?;
                hdr.ref_pic_list_mod_l1.push((idc, val));
            }
        }

        // pred_weight_table() (ITU-T H.264 §7.3.3.2)
        if (pps.weighted_pred_flag && matches!(hdr.slice_type, SliceType::P | SliceType::Sp))
            || (pps.weighted_bipred_idc == 1 && hdr.slice_type == SliceType::B)
        {
            hdr.pred_weight_table = Some(parse_pred_weight_table(
                br,
                hdr.slice_type,
                hdr.num_ref_idx_l0_active_minus1,
                hdr.num_ref_idx_l1_active_minus1,
                sps.chroma_format_idc != 0,
            )?);
        }

        if nal_ref_idc != 0 {
            parse_dec_ref_pic_marking(br, unit_type, &mut hdr.mmco_ops)?;
        }

        if pps.cabac && !matches!(hdr.slice_type, SliceType::I | SliceType::Si) {
            let init_idc = br.read_ue()?;
            if init_idc > 2 {
                return Err(MediaError::InvalidData(format!(
                    "invalid H.264 cabac_init_idc {init_idc} (expected 0..=2)"
                )));
            }
            hdr.cabac_init_idc = u8::try_from(init_idc).unwrap_or(0);
        }

        hdr.slice_qp_delta = br.read_se()?;

        if pps.deblocking_filter_control_present_flag {
            let disable_dbf = br.read_ue()?;
            hdr.disable_deblocking_filter_idc = disable_dbf;
            if disable_dbf != 1 {
                let _alpha = br.read_se()?;
                let _beta = br.read_se()?;
            }
        }

        Ok(hdr)
    }
}

fn parse_dec_ref_pic_marking(
    br: &mut BitReader<'_>,
    unit_type: NalUnitType,
    mmco_ops: &mut Vec<MmcoOp>,
) -> Result<()> {
    if unit_type == NalUnitType::SliceIdr {
        let _no_output_of_prior_pics_flag = br.read_bit()?;
        let _long_term_reference_flag = br.read_bit()?;
    } else if br.read_bit()? {
        loop {
            let op = br.read_ue()?;
            if op == 0 {
                break;
            }
            match op {
                1 => {
                    let difference_of_pic_nums_minus1 = br.read_ue()?;
                    mmco_ops.push(MmcoOp::MarkShortTermUnused {
                        difference_of_pic_nums_minus1,
                    });
                }
                2 | 4 | 6 => {
                    let _ = br.read_ue()?;
                    mmco_ops.push(MmcoOp::Other(op));
                }
                3 => {
                    let _ = br.read_ue()?;
                    let _ = br.read_ue()?;
                    mmco_ops.push(MmcoOp::Other(op));
                }
                5 => mmco_ops.push(MmcoOp::ResetAll),
                _ => mmco_ops.push(MmcoOp::Other(op)),
            }
        }
    }
    Ok(())
}

fn parse_weight_list(
    br: &mut BitReader<'_>,
    active_minus1: u32,
    luma_denom: u8,
    chroma_denom: u8,
    has_chroma: bool,
) -> Result<Vec<RefWeight>> {
    let default_luma = 1_i32 << luma_denom;
    let default_chroma = 1_i32 << chroma_denom;
    let count = usize::try_from(active_minus1.saturating_add(1))
        .map_err(|_| MediaError::InvalidData("pred_weight_table list count overflow".to_owned()))?
        .min(32);
    let mut list = Vec::with_capacity(count);
    for _ in 0..count {
        let (luma_weight, luma_offset) = if br.read_bit()? {
            (br.read_se()?, br.read_se()?)
        } else {
            (default_luma, 0)
        };
        let mut chroma_weight = [default_chroma; 2];
        let mut chroma_offset = [0_i32; 2];
        if has_chroma && br.read_bit()? {
            for idx in 0..2 {
                chroma_weight[idx] = br.read_se()?;
                chroma_offset[idx] = br.read_se()?;
            }
        }
        list.push(RefWeight {
            luma_weight,
            luma_offset,
            chroma_weight,
            chroma_offset,
        });
    }
    Ok(list)
}

fn parse_pred_weight_table(
    br: &mut BitReader<'_>,
    slice_type: SliceType,
    l0_active_minus1: u32,
    l1_active_minus1: u32,
    has_chroma: bool,
) -> Result<PredWeightTable> {
    let raw_luma_denom = br.read_ue()?;
    if raw_luma_denom > 7 {
        return Err(MediaError::InvalidData(format!(
            "luma_log2_weight_denom {raw_luma_denom} out of range (0..=7)"
        )));
    }
    let luma_denom = u8::try_from(raw_luma_denom).unwrap_or(0);
    let chroma_denom = if has_chroma {
        let raw_chroma_denom = br.read_ue()?;
        if raw_chroma_denom > 7 {
            return Err(MediaError::InvalidData(format!(
                "chroma_log2_weight_denom {raw_chroma_denom} out of range (0..=7)"
            )));
        }
        u8::try_from(raw_chroma_denom).unwrap_or(0)
    } else {
        0
    };

    let l0 = parse_weight_list(br, l0_active_minus1, luma_denom, chroma_denom, has_chroma)?;
    let l1 = if slice_type == SliceType::B {
        parse_weight_list(br, l1_active_minus1, luma_denom, chroma_denom, has_chroma)?
    } else {
        Vec::new()
    };

    Ok(PredWeightTable {
        luma_log2_weight_denom: luma_denom,
        chroma_log2_weight_denom: chroma_denom,
        l0,
        l1,
    })
}
