//! H.264 Picture Parameter Set (PPS) parser (ITU-T H.264 §7.3.2.2).

use media_core::{MediaError, Result};
use media_io::BitReader;

use crate::h264::nal::remove_emulation_prevention_bytes;
use crate::h264::scaling::{RawScalingMatrices, parse_scaling_list_4x4, parse_scaling_list_8x8};

/// Parsed H.264 Picture Parameter Set.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct PictureParameterSet {
    /// `pic_parameter_set_id` (0..=255).
    pub id: u32,
    /// Referenced `seq_parameter_set_id` (0..=31).
    pub sps_id: u32,
    /// `entropy_coding_mode_flag` (`false` = CAVLC, `true` = CABAC).
    pub cabac: bool,
    /// `bottom_field_pic_order_in_frame_present_flag`.
    pub pic_order_present_flag: bool,
    /// `num_slice_groups_minus1`.
    pub num_slice_groups_minus1: u32,
    /// `num_ref_idx_l0_default_active_minus1`.
    pub num_ref_idx_l0_default_active_minus1: u32,
    /// `num_ref_idx_l1_default_active_minus1`.
    pub num_ref_idx_l1_default_active_minus1: u32,
    /// `weighted_pred_flag`.
    pub weighted_pred_flag: bool,
    /// `weighted_bipred_idc`.
    pub weighted_bipred_idc: u8,
    /// `pic_init_qp_minus26`.
    pub pic_init_qp_minus26: i32,
    /// `pic_init_qs_minus26`.
    pub pic_init_qs_minus26: i32,
    /// `chroma_qp_index_offset`.
    pub chroma_qp_index_offset: i32,
    /// `deblocking_filter_control_present_flag`.
    pub deblocking_filter_control_present_flag: bool,
    /// `constrained_intra_pred_flag`.
    pub constrained_intra_pred_flag: bool,
    /// `redundant_pic_cnt_present_flag`.
    pub redundant_pic_cnt_present_flag: bool,
    /// High Profile `transform_8x8_mode_flag` (`false` when absent).
    pub transform_8x8_mode_flag: bool,
    /// High Profile `second_chroma_qp_index_offset` (defaults to `chroma_qp_index_offset`).
    pub second_chroma_qp_index_offset: i32,
    /// Signaled High Profile scaling matrices (`pic_scaling_matrix_present_flag`).
    pub(crate) scaling_matrices: RawScalingMatrices,
}

impl PictureParameterSet {
    /// Parses a PPS NAL unit payload (excluding the 1-byte NAL header).
    pub fn parse_rbsp(nal_payload: &[u8]) -> Result<Self> {
        let rbsp = remove_emulation_prevention_bytes(nal_payload);
        let mut br = BitReader::new(&rbsp);

        let id = br.read_ue()?;
        if id > 255 {
            return Err(MediaError::InvalidData(format!(
                "PPS id {id} out of range (0..=255)"
            )));
        }
        let sps_id = br.read_ue()?;
        if sps_id > 31 {
            return Err(MediaError::InvalidData(format!(
                "PPS sps_id {sps_id} out of range (0..=31)"
            )));
        }

        let cabac = br.read_bit()?;
        let pic_order_present_flag = br.read_bit()?;
        let num_slice_groups_minus1 = br.read_ue()?;
        if num_slice_groups_minus1 > 0 {
            return Err(MediaError::UnsupportedFormat(
                "H.264 FMO (num_slice_groups_minus1 > 0) is unsupported".to_owned(),
            ));
        }

        let num_ref_idx_l0_default_active_minus1 = br.read_ue()?;
        let num_ref_idx_l1_default_active_minus1 = br.read_ue()?;
        let weighted_pred_flag = br.read_bit()?;
        let weighted_bipred_idc = u8::try_from(br.read_bits(2)?).unwrap_or(0);
        let pic_init_qp_minus26 = br.read_se()?;
        let qs_init_minus26 = br.read_se()?;
        let chroma_qp_index_offset = br.read_se()?;
        let deblocking_filter_control_present_flag = br.read_bit()?;
        let constrained_intra_pred_flag = br.read_bit()?;
        let redundant_pic_cnt_present_flag = br.read_bit()?;

        let (transform_8x8_mode_flag, second_chroma_qp_index_offset, scaling_matrices) =
            if more_rbsp_data(&rbsp, br.bits_remaining()) {
                let transform_8x8 = br.read_bit()?;
                let pic_scaling_matrix_present_flag = br.read_bit()?;
                let mut scaling = RawScalingMatrices {
                    present: pic_scaling_matrix_present_flag,
                    ..RawScalingMatrices::default()
                };
                if pic_scaling_matrix_present_flag {
                    let count = 6 + if transform_8x8 { 2 } else { 0 };
                    for idx in 0..count {
                        if br.read_bit()? {
                            if idx < 6 {
                                scaling.lists_4x4[idx] = parse_scaling_list_4x4(&mut br)?;
                            } else {
                                scaling.lists_8x8[idx - 6] = parse_scaling_list_8x8(&mut br)?;
                            }
                        }
                    }
                }
                let second_chroma = br.read_se()?;
                (transform_8x8, second_chroma, scaling)
            } else {
                (false, chroma_qp_index_offset, RawScalingMatrices::default())
            };

        Ok(Self {
            id,
            sps_id,
            cabac,
            pic_order_present_flag,
            num_slice_groups_minus1,
            num_ref_idx_l0_default_active_minus1,
            num_ref_idx_l1_default_active_minus1,
            weighted_pred_flag,
            weighted_bipred_idc,
            pic_init_qp_minus26,
            pic_init_qs_minus26: qs_init_minus26,
            chroma_qp_index_offset,
            deblocking_filter_control_present_flag,
            constrained_intra_pred_flag,
            redundant_pic_cnt_present_flag,
            transform_8x8_mode_flag,
            second_chroma_qp_index_offset,
            scaling_matrices,
        })
    }
}

fn more_rbsp_data(rbsp: &[u8], bits_remaining: usize) -> bool {
    let total_bits = rbsp.len() * 8;
    if bits_remaining == 0 || bits_remaining > total_bits {
        return false;
    }
    let Some(last_nz) = rbsp.iter().rposition(|&b| b != 0) else {
        return false;
    };
    let bit_pos = total_bits - bits_remaining;
    let stop_bit_pos = last_nz * 8 + (7 - rbsp[last_nz].trailing_zeros() as usize);
    bit_pos < stop_bit_pos
}
