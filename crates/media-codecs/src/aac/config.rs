//! ISO/IEC 14496-3 `AudioSpecificConfig` parser for AAC-LC.

use media_core::{MediaError, Result};
use media_io::BitReader;

use crate::aac::tables::SAMPLE_RATES;

/// Parsed AAC `AudioSpecificConfig` metadata (`esds` `DecoderSpecificInfo`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioSpecificConfig {
    /// MPEG-4 Audio Object Type (`2` = AAC-LC).
    pub audio_object_type: u8,
    /// Sampling frequency index (`0..=11`) used for scalefactor band lookup.
    pub sampling_frequency_index: u8,
    /// Output sample rate in Hz.
    pub sample_rate: u32,
    /// MPEG-4 channel configuration (`1..=6`).
    pub channel_configuration: u8,
    /// Coded frame length in samples per channel (`1024`).
    pub frame_length: usize,
}

impl AudioSpecificConfig {
    /// Parses an ISO/IEC 14496-3 `AudioSpecificConfig` byte sequence.
    pub fn parse(data: &[u8]) -> Result<Self> {
        if data.len() < 2 {
            return Err(MediaError::InvalidData(
                "AAC AudioSpecificConfig must be at least 2 bytes".to_owned(),
            ));
        }

        let mut br = BitReader::new(data);
        let raw_aot = br.read_bits(5)?;
        let audio_object_type = if raw_aot == 31 {
            32 + u8::try_from(br.read_bits(6)?).unwrap_or(0)
        } else {
            u8::try_from(raw_aot).unwrap_or(0)
        };
        if audio_object_type != 2 {
            return Err(MediaError::UnsupportedFormat(format!(
                "unsupported AAC Audio Object Type {audio_object_type} (only AAC-LC / AOT 2 supported)"
            )));
        }

        let sfi = u8::try_from(br.read_bits(4)?).unwrap_or(15);
        let (sampling_frequency_index, sample_rate) = if sfi == 15 {
            let rate = br.read_bits(24)?;
            if rate == 0 {
                return Err(MediaError::InvalidData(
                    "AAC explicit sample rate must be non-zero".to_owned(),
                ));
            }
            (rate_to_swb_index(rate), rate)
        } else {
            let rate = SAMPLE_RATES.get(usize::from(sfi)).copied().ok_or_else(|| {
                MediaError::InvalidData(format!("invalid AAC sampling_frequency_index {sfi}"))
            })?;
            // 7350 Hz (index 12) shares the 8000 Hz SWB table (index 11).
            (sfi.min(11), rate)
        };

        let channel_configuration = u8::try_from(br.read_bits(4)?).unwrap_or(0);
        if !(1..=6).contains(&channel_configuration) {
            return Err(MediaError::UnsupportedFormat(format!(
                "unsupported AAC channel_configuration {channel_configuration}"
            )));
        }

        // GASpecificConfig for AAC-LC (AOT 2) when remaining bits exist.
        if br.bits_remaining() >= 3 {
            let frame_length_flag = br.read_bit()?;
            if frame_length_flag {
                return Err(MediaError::UnsupportedFormat(
                    "AAC 960-sample frame_length_flag is not supported".to_owned(),
                ));
            }
            let depends_on_core_coder = br.read_bit()?;
            if depends_on_core_coder && br.bits_remaining() >= 14 {
                br.skip_bits(14)?;
            }
            let _extension_flag = br.read_bit()?;
        }

        Ok(Self {
            audio_object_type,
            sampling_frequency_index,
            sample_rate,
            channel_configuration,
            frame_length: 1024,
        })
    }

    /// Constructs fallback AAC-LC configuration from container [`media_core::AudioParameters`].
    pub fn from_audio_params(sample_rate: u32, channels: u16) -> Result<Self> {
        if sample_rate == 0 {
            return Err(MediaError::InvalidData(
                "AAC sample_rate must be non-zero".to_owned(),
            ));
        }
        if !(1..=6).contains(&channels) {
            return Err(MediaError::UnsupportedFormat(format!(
                "unsupported AAC channel count {channels}"
            )));
        }
        Ok(Self {
            audio_object_type: 2,
            sampling_frequency_index: rate_to_swb_index(sample_rate),
            sample_rate,
            channel_configuration: u8::try_from(channels).unwrap_or(2),
            frame_length: 1024,
        })
    }
}

/// Maps an arbitrary sample rate to the ISO/IEC 14496-3 scalefactor band table index (`0..=11`).
fn rate_to_swb_index(sample_rate: u32) -> u8 {
    match sample_rate {
        92_017.. => 0,
        75_132..=92_016 => 1,
        55_426..=75_131 => 2,
        46_009..=55_425 => 3,
        37_566..=46_008 => 4,
        27_713..=37_565 => 5,
        23_004..=27_712 => 6,
        18_783..=23_003 => 7,
        13_856..=18_782 => 8,
        11_502..=13_855 => 9,
        9_391..=11_501 => 10,
        _ => 11,
    }
}
