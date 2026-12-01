//! ISO/IEC 14496-3 AAC-LC `raw_data_block` bitstream syntax parser.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss
)]

use media_core::{MediaError, Result};
use media_io::BitReader;

use crate::aac::tables::{SWB_OFFSET_LONG_1024, SWB_OFFSET_SHORT_128, sf_trie, spectral_trie};

/// Special codebook IDs in ISO/IEC 14496-3 §4.6.3.
pub const ZERO_HCB: u8 = 0;
/// Boundary between 4-tuple (`1..=4`) and 2-tuple (`5..=11`) codebooks.
pub const FIRST_PAIR_HCB: u8 = 5;
/// Spectral escape codebook ID (`11`).
pub const ESC_HCB: u8 = 11;
/// Perceptual Noise Substitution (PNS) codebook ID (`13`).
pub const NOISE_HCB: u8 = 13;
/// Intensity stereo out-of-phase codebook ID (`14`).
pub const INTENSITY_HCB2: u8 = 14;
/// Intensity stereo in-phase codebook ID (`15`).
pub const INTENSITY_HCB: u8 = 15;

/// AAC window sequence (`window_sequence`, 2 bits).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WindowSequence {
    /// Standard 2048-sample long MDCT window (`0`).
    #[default]
    OnlyLong = 0,
    /// Transition from long to short (`1`).
    LongStart = 1,
    /// Eight consecutive 256-sample short MDCT windows (`2`).
    EightShort = 2,
    /// Transition from short back to long (`3`).
    LongStop = 3,
}

impl WindowSequence {
    fn from_raw(raw: u32) -> Self {
        match raw & 3 {
            1 => Self::LongStart,
            2 => Self::EightShort,
            3 => Self::LongStop,
            _ => Self::OnlyLong,
        }
    }

    /// Returns `true` if this is [`WindowSequence::EightShort`].
    pub const fn is_short(self) -> bool {
        matches!(self, Self::EightShort)
    }
}

/// Shared or per-channel `ics_info()` header.
#[derive(Debug, Clone)]
pub struct IcsInfo {
    /// Frame window sequence.
    pub window_sequence: WindowSequence,
    /// `window_shape` (`false` = sine, `true` = KBD).
    pub window_shape: bool,
    /// Highest coded scalefactor band + 1 (`0..=num_swb`).
    pub max_sfb: usize,
    /// Number of window groups (`1` for long, `1..=8` for short).
    pub num_window_groups: usize,
    /// Number of short windows inside each group (sums to 1 for long, 8 for short).
    pub window_group_length: [usize; 8],
}

impl IcsInfo {
    fn parse(br: &mut BitReader<'_>, sfi: u8) -> Result<Self> {
        let _ics_reserved_bit = br.read_bit()?;
        let window_sequence = WindowSequence::from_raw(br.read_bits(2)?);
        let window_shape = br.read_bit()?;

        let mut window_group_length = [0_usize; 8];
        let (max_sfb, num_window_groups) = if window_sequence.is_short() {
            let max_sfb = br.read_bits(4)? as usize;
            let num_swb = SWB_OFFSET_SHORT_128[usize::from(sfi)].len() - 1;
            if max_sfb > num_swb {
                return Err(MediaError::InvalidData(format!(
                    "AAC short max_sfb {max_sfb} exceeds num_swb {num_swb}"
                )));
            }
            let sfg = br.read_bits(7)?;
            let mut groups = 1_usize;
            window_group_length[0] = 1;
            for i in 0..7 {
                if ((sfg >> (6 - i)) & 1) == 0 {
                    groups += 1;
                    window_group_length[groups - 1] = 1;
                } else {
                    window_group_length[groups - 1] += 1;
                }
            }
            (max_sfb, groups)
        } else {
            let max_sfb = br.read_bits(6)? as usize;
            let num_swb = SWB_OFFSET_LONG_1024[usize::from(sfi)].len() - 1;
            if max_sfb > num_swb {
                return Err(MediaError::InvalidData(format!(
                    "AAC long max_sfb {max_sfb} exceeds num_swb {num_swb}"
                )));
            }
            let predictor_data_present = br.read_bit()?;
            if predictor_data_present {
                return Err(MediaError::UnsupportedFormat(
                    "AAC Main LTP/predictor_data is not supported in AAC-LC".to_owned(),
                ));
            }
            window_group_length[0] = 1;
            (max_sfb, 1)
        };

        Ok(Self {
            window_sequence,
            window_shape,
            max_sfb,
            num_window_groups,
            window_group_length,
        })
    }
}

/// One decoded section in `section_data()`.
#[derive(Debug, Clone, Copy)]
pub struct Section {
    /// Codebook index (`0..=15`).
    pub cb: u8,
    /// Starting scalefactor band (inclusive).
    pub start_sfb: usize,
    /// Ending scalefactor band (exclusive).
    pub end_sfb: usize,
}

/// AAC noiseless-coded pulse data for long blocks.
#[derive(Debug, Clone)]
pub struct PulseData {
    /// Starting scalefactor band index.
    pub start_sfb: usize,
    /// Relative bin offsets from previous pulse (or SFB start for first).
    pub offset: [usize; 4],
    /// Pulse amplitudes (`0..=15`).
    pub amp: [i32; 4],
    /// Number of pulses (`1..=4`).
    pub count: usize,
}

/// One Temporal Noise Shaping (TNS) filter definition.
#[derive(Debug, Clone)]
pub struct TnsFilter {
    /// Span in scalefactor bands.
    pub length: usize,
    /// LPC order (`0..=20`).
    pub order: usize,
    /// Filtering direction (`true` = downward from high bin to low bin).
    pub direction: bool,
    /// `coef_res + 3` (`3` or `4`).
    pub coef_res_bits: u8,
    /// Dequantized signed reflection coefficients.
    pub coef: [f64; 32],
}

/// Per-window TNS filters.
#[derive(Debug, Clone, Default)]
pub struct TnsWindow {
    /// Filters active on this window (`0..=3`).
    pub filters: Vec<TnsFilter>,
}

/// Parsed Individual Channel Stream (`individual_channel_stream`).
#[derive(Debug, Clone)]
pub struct IndividualChannelStream {
    /// Global gain (`0..=255`).
    pub global_gain: u8,
    /// Window and group metadata.
    pub info: IcsInfo,
    /// Codebook per `[group][sfb]` (max 8 groups x 51 bands).
    pub sfb_cb: [[u8; 52]; 8],
    /// Differential/decoded scalefactors, PNS noise energies, or IS positions per `[group][sfb]`.
    pub scale_factors: [[i32; 52]; 8],
    /// Quantized spectral coefficients (`1024` samples, laid out as `8 x 128` for short blocks).
    pub spec: [i32; 1024],
    /// Optional TNS filter data per window (`1` for long, `8` for short).
    pub tns: Vec<TnsWindow>,
}

/// Mid/Side stereo mask parsed in `channel_pair_element`.
#[derive(Debug, Clone)]
pub struct MsMask {
    /// Mode (`0` = all off, `1` = explicit bits per group/sfb, `2` = all on).
    pub mode: u8,
    /// Per `[group][sfb]` boolean mask when `mode == 1`.
    pub used: [[bool; 52]; 8],
}

/// Parsed syntactic element inside `raw_data_block`.
#[derive(Debug, Clone)]
pub enum RawDataElement {
    /// Single Channel Element (`ID_SCE` or `ID_LFE`).
    Single(Box<IndividualChannelStream>),
    /// Channel Pair Element (`ID_CPE`).
    Pair {
        /// Shared M/S stereo mask (all off when `common_window == false`).
        ms_mask: Box<MsMask>,
        /// Left channel ICS.
        left: Box<IndividualChannelStream>,
        /// Right channel ICS.
        right: Box<IndividualChannelStream>,
    },
}

/// Parses a single AAC-LC `raw_data_block()` access unit from `data`.
pub fn parse_raw_data_block(data: &[u8], sfi: u8) -> Result<Vec<RawDataElement>> {
    let mut br = BitReader::new(data);
    let mut elements = Vec::new();

    while br.bits_remaining() >= 3 {
        let id_syn_ele = br.read_bits(3)?;
        match id_syn_ele {
            // ID_SCE (0) or ID_LFE (3)
            0 | 3 => {
                let _tag = br.read_bits(4)?;
                let ics = parse_ics(&mut br, sfi, None)?;
                elements.push(RawDataElement::Single(Box::new(ics)));
            }
            // ID_CPE (1)
            1 => {
                let _tag = br.read_bits(4)?;
                let common_window = br.read_bit()?;
                let (shared_info, ms_mask) = if common_window {
                    let info = IcsInfo::parse(&mut br, sfi)?;
                    let mask = parse_ms_mask(&mut br, &info)?;
                    (Some(info), Box::new(mask))
                } else {
                    (
                        None,
                        Box::new(MsMask {
                            mode: 0,
                            used: [[false; 52]; 8],
                        }),
                    )
                };
                let left = parse_ics(&mut br, sfi, shared_info.clone())?;
                let right = parse_ics(&mut br, sfi, shared_info)?;
                elements.push(RawDataElement::Pair {
                    ms_mask,
                    left: Box::new(left),
                    right: Box::new(right),
                });
            }
            // ID_DSE (4)
            4 => skip_dse(&mut br)?,
            // ID_FIL (6)
            6 => skip_fil(&mut br)?,
            // ID_END (7)
            7 => break,
            other => {
                return Err(MediaError::UnsupportedFormat(format!(
                    "unsupported AAC syntactic element id {other}"
                )));
            }
        }
    }

    Ok(elements)
}

fn parse_ms_mask(br: &mut BitReader<'_>, info: &IcsInfo) -> Result<MsMask> {
    let mode = u8::try_from(br.read_bits(2)?).unwrap_or(0);
    let mut used = [[false; 52]; 8];
    if mode == 1 {
        for group_used in used.iter_mut().take(info.num_window_groups) {
            for slot in group_used.iter_mut().take(info.max_sfb) {
                *slot = br.read_bit()?;
            }
        }
    }
    Ok(MsMask { mode, used })
}

fn skip_dse(br: &mut BitReader<'_>) -> Result<()> {
    let _tag = br.read_bits(4)?;
    let align = br.read_bit()?;
    let mut cnt = br.read_bits(8)? as usize;
    if cnt == 255 {
        cnt += br.read_bits(8)? as usize;
    }
    if align {
        br.align_to_byte();
    }
    br.skip_bits(cnt * 8)
}

fn skip_fil(br: &mut BitReader<'_>) -> Result<()> {
    let mut cnt = br.read_bits(4)? as usize;
    if cnt == 15 {
        let esc = br.read_bits(8)? as usize;
        cnt = cnt.saturating_add(esc).saturating_sub(1);
    }
    br.skip_bits(cnt * 8)
}

fn parse_ics(
    br: &mut BitReader<'_>,
    sfi: u8,
    shared_info: Option<IcsInfo>,
) -> Result<IndividualChannelStream> {
    let global_gain = u8::try_from(br.read_bits(8)?).unwrap_or(0);
    let info = match shared_info {
        Some(i) => i,
        None => IcsInfo::parse(br, sfi)?,
    };

    let parsed_sections = parse_section_data(br, &info)?;
    let scale_factors = parse_scale_factor_data(br, global_gain, &info, &parsed_sections.sfb_cb)?;

    let pulse = if br.read_bit()? {
        if info.window_sequence.is_short() {
            return Err(MediaError::InvalidData(
                "AAC pulse_data is forbidden in short windows".to_owned(),
            ));
        }
        Some(parse_pulse_data(br, sfi)?)
    } else {
        None
    };

    let tns = if br.read_bit()? {
        parse_tns_data(br, &info)?
    } else {
        Vec::new()
    };

    if br.read_bit()? {
        return Err(MediaError::UnsupportedFormat(
            "AAC SSR gain_control_data is not supported in AAC-LC".to_owned(),
        ));
    }

    let mut spec = [0_i32; 1024];
    parse_spectral_data(br, sfi, &info, &parsed_sections.sections, &mut spec)?;
    if let Some(p) = pulse {
        apply_pulse_data(&p, sfi, &mut spec);
    }

    Ok(IndividualChannelStream {
        global_gain,
        info,
        sfb_cb: parsed_sections.sfb_cb,
        scale_factors,
        spec,
        tns,
    })
}

struct ParsedSections {
    sections: [Vec<Section>; 8],
    sfb_cb: [[u8; 52]; 8],
}

fn parse_section_data(br: &mut BitReader<'_>, info: &IcsInfo) -> Result<ParsedSections> {
    let sect_bits: u8 = if info.window_sequence.is_short() {
        3
    } else {
        5
    };
    let sect_esc_val = (1_u32 << sect_bits) - 1;
    let mut sections: [Vec<Section>; 8] = Default::default();
    let mut sfb_cb = [[ZERO_HCB; 52]; 8];

    for g in 0..info.num_window_groups {
        let mut k = 0_usize;
        while k < info.max_sfb {
            let cb = u8::try_from(br.read_bits(4)?).unwrap_or(0);
            let mut sect_len = 0_usize;
            loop {
                let incr = br.read_bits(sect_bits)?;
                sect_len += incr as usize;
                if incr < sect_esc_val {
                    break;
                }
                if k + sect_len > info.max_sfb {
                    return Err(MediaError::InvalidData(
                        "AAC section length exceeds max_sfb".to_owned(),
                    ));
                }
            }
            if sect_len == 0 || k + sect_len > info.max_sfb {
                return Err(MediaError::InvalidData(format!(
                    "invalid AAC section length {sect_len} at sfb {k}/{}",
                    info.max_sfb
                )));
            }
            for slot in &mut sfb_cb[g][k..(k + sect_len)] {
                *slot = cb;
            }
            sections[g].push(Section {
                cb,
                start_sfb: k,
                end_sfb: k + sect_len,
            });
            k += sect_len;
        }
    }

    Ok(ParsedSections { sections, sfb_cb })
}

fn parse_scale_factor_data(
    br: &mut BitReader<'_>,
    global_gain: u8,
    info: &IcsInfo,
    sfb_cb: &[[u8; 52]; 8],
) -> Result<[[i32; 52]; 8]> {
    let trie = sf_trie();
    let mut sf = i32::from(global_gain);
    let mut is_pos = 0_i32;
    let mut noise_nrg = i32::from(global_gain) - 90;
    let mut noise_pcm = true;
    let mut out = [[0_i32; 52]; 8];

    for g in 0..info.num_window_groups {
        for sfb in 0..info.max_sfb {
            let cb = sfb_cb[g][sfb];
            match cb {
                ZERO_HCB => {}
                INTENSITY_HCB | INTENSITY_HCB2 => {
                    let dpcm = trie.decode(br)? as i32 - 60;
                    is_pos += dpcm;
                    out[g][sfb] = is_pos;
                }
                NOISE_HCB => {
                    let delta = if noise_pcm {
                        noise_pcm = false;
                        br.read_bits(9)? as i32 - 256
                    } else {
                        trie.decode(br)? as i32 - 60
                    };
                    noise_nrg += delta;
                    out[g][sfb] = noise_nrg;
                }
                1..=11 => {
                    let dpcm = trie.decode(br)? as i32 - 60;
                    sf += dpcm;
                    out[g][sfb] = sf;
                }
                other => {
                    return Err(MediaError::InvalidData(format!(
                        "invalid AAC codebook id {other} in scale_factor_data"
                    )));
                }
            }
        }
    }
    Ok(out)
}

fn parse_pulse_data(br: &mut BitReader<'_>, sfi: u8) -> Result<PulseData> {
    let number_pulse = br.read_bits(2)? as usize;
    let start_sfb = br.read_bits(6)? as usize;
    let num_swb = SWB_OFFSET_LONG_1024[usize::from(sfi)].len() - 1;
    if start_sfb >= num_swb {
        return Err(MediaError::InvalidData(format!(
            "AAC pulse_start_sfb {start_sfb} out of bounds ({num_swb})"
        )));
    }
    let mut offset = [0_usize; 4];
    let mut amp = [0_i32; 4];
    for i in 0..=number_pulse {
        offset[i] = br.read_bits(5)? as usize;
        amp[i] = br.read_bits(4)? as i32;
    }
    Ok(PulseData {
        start_sfb,
        offset,
        amp,
        count: number_pulse + 1,
    })
}

fn apply_pulse_data(pulse: &PulseData, sfi: u8, spec: &mut [i32; 1024]) {
    let swb = SWB_OFFSET_LONG_1024[usize::from(sfi)];
    let mut k = usize::from(swb[pulse.start_sfb]);
    for i in 0..pulse.count {
        k += pulse.offset[i];
        if k < 1024 {
            if spec[k] > 0 {
                spec[k] += pulse.amp[i];
            } else {
                spec[k] -= pulse.amp[i];
            }
        }
    }
}

fn parse_tns_data(br: &mut BitReader<'_>, info: &IcsInfo) -> Result<Vec<TnsWindow>> {
    let is_short = info.window_sequence.is_short();
    let num_windows = if is_short { 8 } else { 1 };
    let n_filt_bits: u8 = if is_short { 1 } else { 2 };
    let len_bits: u8 = if is_short { 4 } else { 6 };
    let order_bits: u8 = if is_short { 3 } else { 5 };

    let mut windows = Vec::with_capacity(num_windows);
    for _ in 0..num_windows {
        let n_filt = br.read_bits(n_filt_bits)? as usize;
        let mut win = TnsWindow::default();
        if n_filt > 0 {
            let coef_res_bits: u8 = if br.read_bit()? { 4 } else { 3 };
            for _ in 0..n_filt {
                let length = br.read_bits(len_bits)? as usize;
                let order = br.read_bits(order_bits)? as usize;
                if order > 20 {
                    return Err(MediaError::InvalidData(format!(
                        "AAC TNS filter order {order} exceeds 20"
                    )));
                }
                let mut filter = TnsFilter {
                    length,
                    order,
                    direction: false,
                    coef_res_bits,
                    coef: [0.0; 32],
                };
                if order > 0 {
                    filter.direction = br.read_bit()?;
                    let compress = u8::from(br.read_bit()?);
                    let coef_bits = coef_res_bits - compress;
                    let sign_thresh = 1_i32 << (coef_bits - 1);
                    let mod_val = 1_i32 << coef_bits;
                    let iq_pos = (f64::from(1_u32 << (coef_res_bits - 1)) - 0.5)
                        / std::f64::consts::FRAC_PI_2;
                    let iq_neg = (f64::from(1_u32 << (coef_res_bits - 1)) + 0.5)
                        / std::f64::consts::FRAC_PI_2;
                    for slot in &mut filter.coef[..order] {
                        let raw = br.read_bits(coef_bits)? as i32;
                        let signed = if raw >= sign_thresh {
                            raw - mod_val
                        } else {
                            raw
                        };
                        let denom = if signed >= 0 { iq_pos } else { iq_neg };
                        *slot = (f64::from(signed) / denom).sin();
                    }
                }
                win.filters.push(filter);
            }
        }
        windows.push(win);
    }
    Ok(windows)
}

fn parse_spectral_data(
    br: &mut BitReader<'_>,
    sfi: u8,
    info: &IcsInfo,
    sections: &[Vec<Section>; 8],
    spec: &mut [i32; 1024],
) -> Result<()> {
    let is_short = info.window_sequence.is_short();
    let swb_offsets = if is_short {
        SWB_OFFSET_SHORT_128[usize::from(sfi)]
    } else {
        SWB_OFFSET_LONG_1024[usize::from(sfi)]
    };

    let mut w_start = 0_usize;
    for (g, group_sections) in sections.iter().enumerate().take(info.num_window_groups) {
        let group_len = info.window_group_length[g];
        for sec in group_sections {
            if sec.cb == ZERO_HCB || sec.cb >= NOISE_HCB {
                continue;
            }
            let trie = spectral_trie(sec.cb).ok_or_else(|| {
                MediaError::InvalidData(format!("invalid spectral codebook {}", sec.cb))
            })?;
            let dim = if sec.cb < FIRST_PAIR_HCB { 4 } else { 2 };

            for sfb in sec.start_sfb..sec.end_sfb {
                let sfb_start = usize::from(swb_offsets[sfb]);
                let sfb_end = usize::from(swb_offsets[sfb + 1]);
                for w in 0..group_len {
                    let base = (w_start + w) * 128;
                    for k in (sfb_start..sfb_end).step_by(dim) {
                        decode_spectral_tuple(
                            br,
                            trie,
                            sec.cb,
                            &mut spec[base + k..base + k + dim],
                        )?;
                    }
                }
            }
        }
        w_start += group_len;
    }
    Ok(())
}

fn decode_spectral_tuple(
    br: &mut BitReader<'_>,
    trie: &crate::aac::tables::HuffTrie,
    cb: u8,
    out: &mut [i32],
) -> Result<()> {
    let sym = trie.decode(br)?;
    match cb {
        1 | 2 => {
            out[0] = (sym / 27) as i32 - 1;
            out[1] = ((sym / 9) % 3) as i32 - 1;
            out[2] = ((sym / 3) % 3) as i32 - 1;
            out[3] = (sym % 3) as i32 - 1;
        }
        3 | 4 => {
            let mags = [
                (sym / 27) as i32,
                ((sym / 9) % 3) as i32,
                ((sym / 3) % 3) as i32,
                (sym % 3) as i32,
            ];
            for (dst, m) in out.iter_mut().zip(mags) {
                *dst = apply_sign_bit(br, m)?;
            }
        }
        5 | 6 => {
            out[0] = (sym / 9) as i32 - 4;
            out[1] = (sym % 9) as i32 - 4;
        }
        7 | 8 => {
            let m0 = (sym / 8) as i32;
            let m1 = (sym % 8) as i32;
            out[0] = apply_sign_bit(br, m0)?;
            out[1] = apply_sign_bit(br, m1)?;
        }
        9 | 10 => {
            let m0 = (sym / 13) as i32;
            let m1 = (sym % 13) as i32;
            out[0] = apply_sign_bit(br, m0)?;
            out[1] = apply_sign_bit(br, m1)?;
        }
        ESC_HCB => {
            let mut m0 = (sym / 17) as i32;
            let mut m1 = (sym % 17) as i32;
            // Sign bits precede escape magnitude extension per ISO/IEC 14496-3 §4.6.3.3.
            let s0 = if m0 != 0 { Some(br.read_bit()?) } else { None };
            let s1 = if m1 != 0 { Some(br.read_bit()?) } else { None };
            if m0 == 16 {
                m0 = read_escape_value(br)?;
            }
            if m1 == 16 {
                m1 = read_escape_value(br)?;
            }
            out[0] = if s0 == Some(true) { -m0 } else { m0 };
            out[1] = if s1 == Some(true) { -m1 } else { m1 };
        }
        _ => {
            return Err(MediaError::InvalidData(format!(
                "unsupported spectral codebook {cb}"
            )));
        }
    }
    Ok(())
}

fn apply_sign_bit(br: &mut BitReader<'_>, mag: i32) -> Result<i32> {
    if mag == 0 {
        return Ok(0);
    }
    Ok(if br.read_bit()? { -mag } else { mag })
}

fn read_escape_value(br: &mut BitReader<'_>) -> Result<i32> {
    let mut n = 0_u8;
    while br.read_bit()? {
        n += 1;
        if n > 12 {
            return Err(MediaError::InvalidData(
                "AAC HCB_11 escape prefix overflow".to_owned(),
            ));
        }
    }
    let prefix = 1_i32 << (n + 4);
    let suffix = br.read_bits(n + 4)? as i32;
    Ok(prefix + suffix)
}
