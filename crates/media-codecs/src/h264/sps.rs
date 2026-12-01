//! H.264 Sequence Parameter Set (SPS) parser (ITU-T H.264 §7.3.2.1.1).

use media_core::{MediaError, Result};
use media_io::BitReader;

use crate::h264::nal::remove_emulation_prevention_bytes;
use crate::h264::scaling::{RawScalingMatrices, parse_scaling_list_4x4, parse_scaling_list_8x8};

/// Parsed H.264 Sequence Parameter Set.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct SequenceParameterSet {
    /// `profile_idc` (e.g., 66 = Baseline, 77 = Main, 100 = High).
    pub profile_idc: u8,
    /// `constraint_set0..5_flag` byte.
    pub constraint_flags: u8,
    /// `level_idc` (e.g., 30 = Level 3.0, 40 = Level 4.0).
    pub level_idc: u8,
    /// `seq_parameter_set_id` (0..=31).
    pub id: u32,
    /// `chroma_format_idc` (1 = 4:2:0).
    pub chroma_format_idc: u32,
    /// Luma bit depth (`8 + bit_depth_luma_minus8`).
    pub bit_depth_luma: u8,
    /// Chroma bit depth (`8 + bit_depth_chroma_minus8`).
    pub bit_depth_chroma: u8,
    /// `log2_max_frame_num_minus4` (0..=12).
    pub log2_max_frame_num_minus4: u32,
    /// `pic_order_cnt_type` (0, 1, or 2).
    pub pic_order_cnt_type: u32,
    /// `log2_max_pic_order_cnt_lsb_minus4` (present when `pic_order_cnt_type == 0`).
    pub log2_max_pic_order_cnt_lsb_minus4: u32,
    /// `max_num_ref_frames`.
    pub max_num_ref_frames: u32,
    /// `gaps_in_frame_num_value_allowed_flag`.
    pub gaps_in_frame_num_value_allowed_flag: bool,
    /// `pic_width_in_mbs_minus1`.
    pub pic_width_in_mbs_minus1: u32,
    /// `pic_height_in_map_units_minus1`.
    pub pic_height_in_map_units_minus1: u32,
    /// `frame_mbs_only_flag`.
    pub frame_mbs_only_flag: bool,
    /// `mb_adaptive_frame_field_flag`.
    pub mb_adaptive_frame_field_flag: bool,
    /// `direct_8x8_inference_flag`.
    pub direct_8x8_inference_flag: bool,
    /// Cropping offsets `(left, right, top, bottom)` in frame units.
    pub crop: (u32, u32, u32, u32),
    /// Signaled High Profile scaling matrices (`seq_scaling_matrix_present_flag`).
    pub(crate) scaling_matrices: RawScalingMatrices,
}

impl SequenceParameterSet {
    /// Parses an SPS NAL unit (excluding the 1-byte NAL header, or pass `&nal[1..]`).
    pub fn parse_rbsp(nal_payload: &[u8]) -> Result<Self> {
        let rbsp = remove_emulation_prevention_bytes(nal_payload);
        let mut br = BitReader::new(&rbsp);

        let profile_idc = u8::try_from(br.read_bits(8)?).unwrap_or(0);
        let constraint_flags = u8::try_from(br.read_bits(8)?).unwrap_or(0);
        let level_idc = u8::try_from(br.read_bits(8)?).unwrap_or(0);
        let id = br.read_ue()?;
        if id > 31 {
            return Err(MediaError::InvalidData(format!(
                "SPS id {id} out of range (0..=31)"
            )));
        }

        let (chroma_format_idc, bit_depth_luma, bit_depth_chroma, scaling_matrices) =
            if is_high_profile(profile_idc) {
                parse_high_profile_fields(&mut br)?
            } else {
                (1, 8, 8, RawScalingMatrices::default())
            };

        let log2_max_frame_num_minus4 = br.read_ue()?;
        if log2_max_frame_num_minus4 > 12 {
            return Err(MediaError::InvalidData(
                "SPS log2_max_frame_num_minus4 > 12".to_owned(),
            ));
        }

        let (pic_order_cnt_type, log2_max_pic_order_cnt_lsb_minus4) = parse_poc_fields(&mut br)?;

        let max_num_ref_frames = br.read_ue()?;
        let gaps_in_frame_num_value_allowed_flag = br.read_bit()?;
        let pic_width_in_mbs_minus1 = br.read_ue()?;
        let pic_height_in_map_units_minus1 = br.read_ue()?;
        let frame_mbs_only_flag = br.read_bit()?;
        let mb_adaptive_frame_field_flag = if frame_mbs_only_flag {
            false
        } else {
            br.read_bit()?
        };
        let direct_8x8_inference_flag = br.read_bit()?;

        let frame_cropping_flag = br.read_bit()?;
        let crop = if frame_cropping_flag {
            (br.read_ue()?, br.read_ue()?, br.read_ue()?, br.read_ue()?)
        } else {
            (0, 0, 0, 0)
        };

        Ok(Self {
            profile_idc,
            constraint_flags,
            level_idc,
            id,
            chroma_format_idc,
            bit_depth_luma,
            bit_depth_chroma,
            log2_max_frame_num_minus4,
            pic_order_cnt_type,
            log2_max_pic_order_cnt_lsb_minus4,
            max_num_ref_frames,
            gaps_in_frame_num_value_allowed_flag,
            pic_width_in_mbs_minus1,
            pic_height_in_map_units_minus1,
            frame_mbs_only_flag,
            mb_adaptive_frame_field_flag,
            direct_8x8_inference_flag,
            crop,
            scaling_matrices,
        })
    }

    /// Returns the coded macroblock-aligned width in pixels.
    pub fn coded_width(&self) -> u32 {
        (self.pic_width_in_mbs_minus1 + 1).saturating_mul(16)
    }

    /// Returns the coded macroblock-aligned height in pixels.
    pub fn coded_height(&self) -> u32 {
        let factor = if self.frame_mbs_only_flag { 1 } else { 2 };
        (self.pic_height_in_map_units_minus1 + 1)
            .saturating_mul(16)
            .saturating_mul(factor)
    }

    /// Returns the cropped display width in pixels.
    pub fn display_width(&self) -> u32 {
        let sub_width_c = if matches!(self.chroma_format_idc, 1 | 2) {
            2
        } else {
            1
        };
        let crop_x = self
            .crop
            .0
            .saturating_add(self.crop.1)
            .saturating_mul(sub_width_c);
        self.coded_width().saturating_sub(crop_x)
    }

    /// Returns the cropped display height in pixels.
    pub fn display_height(&self) -> u32 {
        let sub_height_c = if self.chroma_format_idc == 1 { 2 } else { 1 };
        let frame_unit = if self.frame_mbs_only_flag { 1 } else { 2 };
        let crop_y = self
            .crop
            .2
            .saturating_add(self.crop.3)
            .saturating_mul(sub_height_c)
            .saturating_mul(frame_unit);
        self.coded_height().saturating_sub(crop_y)
    }
}

const fn is_high_profile(profile_idc: u8) -> bool {
    matches!(
        profile_idc,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    )
}

fn parse_high_profile_fields(br: &mut BitReader<'_>) -> Result<(u32, u8, u8, RawScalingMatrices)> {
    let chroma_format_idc = br.read_ue()?;
    if chroma_format_idc == 3 {
        let _separate_colour_plane_flag = br.read_bit()?;
    }
    let bd_luma_minus8 = br.read_ue()?;
    let bd_chroma_minus8 = br.read_ue()?;
    if bd_luma_minus8 > 6 || bd_chroma_minus8 > 6 {
        return Err(MediaError::InvalidData(
            "SPS bit_depth_minus8 out of range".to_owned(),
        ));
    }
    let bit_depth_luma = 8 + u8::try_from(bd_luma_minus8).unwrap_or(0);
    let bit_depth_chroma = 8 + u8::try_from(bd_chroma_minus8).unwrap_or(0);
    let _qpprime_y_zero_transform_bypass_flag = br.read_bit()?;
    let seq_scaling_matrix_present_flag = br.read_bit()?;
    let mut scaling = RawScalingMatrices {
        present: seq_scaling_matrix_present_flag,
        ..RawScalingMatrices::default()
    };
    if seq_scaling_matrix_present_flag {
        let count = if chroma_format_idc == 3 { 12 } else { 8 };
        for i in 0..count {
            if br.read_bit()? {
                if i < 6 {
                    scaling.lists_4x4[i] = parse_scaling_list_4x4(br)?;
                } else if i < 8 {
                    scaling.lists_8x8[i - 6] = parse_scaling_list_8x8(br)?;
                } else {
                    skip_scaling_list(br, 64)?;
                }
            }
        }
    }
    Ok((chroma_format_idc, bit_depth_luma, bit_depth_chroma, scaling))
}

fn parse_poc_fields(br: &mut BitReader<'_>) -> Result<(u32, u32)> {
    let pic_order_cnt_type = br.read_ue()?;
    let mut log2_max_pic_order_cnt_lsb_minus4 = 0_u32;
    match pic_order_cnt_type {
        0 => {
            log2_max_pic_order_cnt_lsb_minus4 = br.read_ue()?;
            if log2_max_pic_order_cnt_lsb_minus4 > 12 {
                return Err(MediaError::InvalidData(
                    "SPS log2_max_pic_order_cnt_lsb_minus4 > 12".to_owned(),
                ));
            }
        }
        1 => {
            let _delta_pic_order_always_zero_flag = br.read_bit()?;
            let _offset_for_non_ref_pic = br.read_se()?;
            let _offset_for_top_to_bottom_field = br.read_se()?;
            let num_ref_frames_in_poc_cycle = br.read_ue()?;
            if num_ref_frames_in_poc_cycle > 255 {
                return Err(MediaError::InvalidData(
                    "num_ref_frames_in_pic_order_cnt_cycle > 255".to_owned(),
                ));
            }
            for _ in 0..num_ref_frames_in_poc_cycle {
                let _ = br.read_se()?;
            }
        }
        2 => {}
        other => {
            return Err(MediaError::InvalidData(format!(
                "invalid pic_order_cnt_type {other}"
            )));
        }
    }
    Ok((pic_order_cnt_type, log2_max_pic_order_cnt_lsb_minus4))
}

fn skip_scaling_list(br: &mut BitReader<'_>, size: usize) -> Result<()> {
    let mut last_scale = 8_i32;
    let mut next_scale = 8_i32;
    for _ in 0..size {
        if next_scale != 0 {
            let delta_scale = br.read_se()?;
            next_scale = (last_scale + delta_scale + 256) % 256;
        }
        if next_scale != 0 {
            last_scale = next_scale;
        }
    }
    Ok(())
}
