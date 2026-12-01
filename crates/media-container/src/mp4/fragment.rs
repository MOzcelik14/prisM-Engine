//! Bounded ISO BMFF fragmented MP4 (`mvex`, `moof`, `traf`, `tfhd`, `tfdt`, `trun`) parsers.

use media_core::{MediaError, Result};
use media_io::{ByteReader, MediaSource};

use crate::mp4::boxes::{MAX_SAMPLES_PER_TRACK, read_box_header};

/// Parsed Track Extends (`trex`) defaults from `moov/mvex`.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ParsedTrex {
    pub track_id: u32,
    #[allow(dead_code)]
    pub default_sample_description_index: u32,
    pub default_sample_duration: u32,
    pub default_sample_size: u32,
    pub default_sample_flags: u32,
}

/// Parsed Movie Extends (`mvex`) container from `moov`.
#[derive(Debug, Default)]
pub(crate) struct ParsedMvex {
    pub fragment_duration: Option<u64>,
    pub trex: Vec<ParsedTrex>,
}

/// Parsed Track Fragment Header (`tfhd`) box.
#[derive(Debug, Clone, Default)]
pub(crate) struct ParsedTfhd {
    pub track_id: u32,
    pub base_data_offset: Option<u64>,
    pub default_sample_duration: Option<u32>,
    pub default_sample_size: Option<u32>,
    pub default_sample_flags: Option<u32>,
    #[allow(dead_code)]
    pub duration_is_empty: bool,
    pub default_base_is_moof: bool,
}

/// Single sample record inside a Track Fragment Run (`trun`) box.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct TrunSample {
    pub duration: Option<u32>,
    pub size: Option<u32>,
    pub flags: Option<u32>,
    pub cts_offset: Option<i64>,
}

/// Parsed Track Fragment Run (`trun`) box.
#[derive(Debug, Default)]
pub(crate) struct ParsedTrun {
    pub data_offset: Option<i32>,
    pub first_sample_flags: Option<u32>,
    pub samples: Vec<TrunSample>,
}

/// Parsed Track Fragment (`traf`) container inside `moof`.
#[derive(Debug, Default)]
pub(crate) struct ParsedTraf {
    pub tfhd: Option<ParsedTfhd>,
    pub base_media_decode_time: Option<u64>,
    pub truns: Vec<ParsedTrun>,
}

/// Parsed Movie Fragment (`moof`) top-level box.
#[derive(Debug, Default)]
pub(crate) struct ParsedMoof {
    pub offset: u64,
    pub trafs: Vec<ParsedTraf>,
}

pub(crate) fn parse_mvex<S: MediaSource>(
    reader: &mut ByteReader<S>,
    end: u64,
) -> Result<ParsedMvex> {
    let mut mvex = ParsedMvex::default();

    while reader.inner_mut().position()? < end {
        let Some(hdr) = read_box_header(reader)? else {
            break;
        };
        let box_end = hdr.end_offset().unwrap_or(end).min(end);
        if box_end < hdr.payload_offset() {
            return Err(MediaError::InvalidData(
                "malformed box inside mvex".to_owned(),
            ));
        }
        match &hdr.fourcc {
            b"mehd" => mvex.fragment_duration = Some(parse_mehd(reader, box_end)?),
            b"trex" => mvex.trex.push(parse_trex(reader, box_end)?),
            _ => {}
        }
        reader.inner_mut().seek_to(box_end)?;
    }

    Ok(mvex)
}

fn parse_mehd<S: MediaSource>(reader: &mut ByteReader<S>, end: u64) -> Result<u64> {
    let version = reader.read_u8()?;
    let _flags = reader.read_u24_be()?;
    let duration = if version == 1 {
        reader.read_u64_be()?
    } else {
        u64::from(reader.read_u32_be()?)
    };
    if reader.inner_mut().position()? > end {
        return Err(MediaError::InvalidData("truncated mehd box".to_owned()));
    }
    Ok(duration)
}

fn parse_trex<S: MediaSource>(reader: &mut ByteReader<S>, end: u64) -> Result<ParsedTrex> {
    let _version_flags = reader.read_u32_be()?;
    let trex = ParsedTrex {
        track_id: reader.read_u32_be()?,
        default_sample_description_index: reader.read_u32_be()?,
        default_sample_duration: reader.read_u32_be()?,
        default_sample_size: reader.read_u32_be()?,
        default_sample_flags: reader.read_u32_be()?,
    };
    if reader.inner_mut().position()? > end {
        return Err(MediaError::InvalidData("truncated trex box".to_owned()));
    }
    Ok(trex)
}

pub(crate) fn parse_moof<S: MediaSource>(
    reader: &mut ByteReader<S>,
    moof_offset: u64,
    end: u64,
) -> Result<ParsedMoof> {
    let mut moof = ParsedMoof {
        offset: moof_offset,
        trafs: Vec::new(),
    };

    while reader.inner_mut().position()? < end {
        let Some(hdr) = read_box_header(reader)? else {
            break;
        };
        let box_end = hdr.end_offset().unwrap_or(end).min(end);
        if box_end < hdr.payload_offset() {
            return Err(MediaError::InvalidData(
                "malformed box inside moof".to_owned(),
            ));
        }
        if &hdr.fourcc == b"traf" {
            moof.trafs.push(parse_traf(reader, box_end)?);
        }
        reader.inner_mut().seek_to(box_end)?;
    }

    Ok(moof)
}

fn parse_traf<S: MediaSource>(reader: &mut ByteReader<S>, end: u64) -> Result<ParsedTraf> {
    let mut traf = ParsedTraf::default();

    while reader.inner_mut().position()? < end {
        let Some(hdr) = read_box_header(reader)? else {
            break;
        };
        let box_end = hdr.end_offset().unwrap_or(end).min(end);
        if box_end < hdr.payload_offset() {
            return Err(MediaError::InvalidData(
                "malformed box inside traf".to_owned(),
            ));
        }
        match &hdr.fourcc {
            b"tfhd" => traf.tfhd = Some(parse_tfhd(reader, box_end)?),
            b"tfdt" => traf.base_media_decode_time = Some(parse_tfdt(reader, box_end)?),
            b"trun" => traf.truns.push(parse_trun(reader, box_end)?),
            _ => {}
        }
        reader.inner_mut().seek_to(box_end)?;
    }

    Ok(traf)
}

fn parse_tfhd<S: MediaSource>(reader: &mut ByteReader<S>, end: u64) -> Result<ParsedTfhd> {
    let _version = reader.read_u8()?;
    let flags = reader.read_u24_be()?;
    let track_id = reader.read_u32_be()?;
    let base_data_offset = if (flags & 0x00_0001) != 0 {
        Some(reader.read_u64_be()?)
    } else {
        None
    };
    if (flags & 0x00_0002) != 0 {
        let _sample_desc_idx = reader.read_u32_be()?;
    }
    let default_sample_duration = if (flags & 0x00_0008) != 0 {
        Some(reader.read_u32_be()?)
    } else {
        None
    };
    let default_sample_size = if (flags & 0x00_0010) != 0 {
        Some(reader.read_u32_be()?)
    } else {
        None
    };
    let default_sample_flags = if (flags & 0x00_0020) != 0 {
        Some(reader.read_u32_be()?)
    } else {
        None
    };
    if reader.inner_mut().position()? > end {
        return Err(MediaError::InvalidData("truncated tfhd box".to_owned()));
    }
    Ok(ParsedTfhd {
        track_id,
        base_data_offset,
        default_sample_duration,
        default_sample_size,
        default_sample_flags,
        duration_is_empty: (flags & 0x01_0000) != 0,
        default_base_is_moof: (flags & 0x02_0000) != 0,
    })
}

fn parse_tfdt<S: MediaSource>(reader: &mut ByteReader<S>, end: u64) -> Result<u64> {
    let version = reader.read_u8()?;
    let _flags = reader.read_u24_be()?;
    let decode_time = if version == 1 {
        reader.read_u64_be()?
    } else {
        u64::from(reader.read_u32_be()?)
    };
    if reader.inner_mut().position()? > end {
        return Err(MediaError::InvalidData("truncated tfdt box".to_owned()));
    }
    Ok(decode_time)
}

fn parse_trun<S: MediaSource>(reader: &mut ByteReader<S>, end: u64) -> Result<ParsedTrun> {
    let version = reader.read_u8()?;
    let flags = reader.read_u24_be()?;
    let sample_count = reader.read_u32_be()? as usize;
    if sample_count > MAX_SAMPLES_PER_TRACK {
        return Err(MediaError::InvalidData(format!(
            "trun sample_count {sample_count} exceeds limit {MAX_SAMPLES_PER_TRACK}"
        )));
    }

    let data_offset = if (flags & 0x00_0001) != 0 {
        Some(reader.read_i32_be()?)
    } else {
        None
    };
    let first_sample_flags = if (flags & 0x00_0004) != 0 {
        Some(reader.read_u32_be()?)
    } else {
        None
    };

    let cur_pos = reader.inner_mut().position()?;
    if cur_pos > end {
        return Err(MediaError::InvalidData("truncated trun box".to_owned()));
    }
    let fields_per_sample = u64::from(((flags & 0x00_0F00) >> 8).count_ones());
    let needed_bytes = (sample_count as u64).saturating_mul(fields_per_sample.saturating_mul(4));
    if needed_bytes > end.saturating_sub(cur_pos) {
        return Err(MediaError::InvalidData(
            "trun sample table exceeds box size".to_owned(),
        ));
    }

    let mut samples = Vec::with_capacity(sample_count);
    for _ in 0..sample_count {
        let duration = if (flags & 0x00_0100) != 0 {
            Some(reader.read_u32_be()?)
        } else {
            None
        };
        let size = if (flags & 0x00_0200) != 0 {
            Some(reader.read_u32_be()?)
        } else {
            None
        };
        let sample_flags = if (flags & 0x00_0400) != 0 {
            Some(reader.read_u32_be()?)
        } else {
            None
        };
        let cts_offset = if (flags & 0x00_0800) != 0 {
            let off = if version == 0 {
                i64::from(reader.read_u32_be()?)
            } else {
                i64::from(reader.read_i32_be()?)
            };
            Some(off)
        } else {
            None
        };
        samples.push(TrunSample {
            duration,
            size,
            flags: sample_flags,
            cts_offset,
        });
    }

    Ok(ParsedTrun {
        data_offset,
        first_sample_flags,
        samples,
    })
}
