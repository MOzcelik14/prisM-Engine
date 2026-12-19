//! Zero-dependency SRT and `WebVTT` subtitle parser, writer, and timeline editor.

use std::fmt::Write as _;

use media_core::{MediaError, Result};

/// A single timed subtitle cue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitleCue {
    /// Inclusive start timestamp in milliseconds.
    pub start_ms: u64,
    /// Exclusive end timestamp in milliseconds.
    pub end_ms: u64,
    /// Cue display text (lines separated by `\n`).
    pub text: String,
}

/// Ordered collection of [`SubtitleCue`] entries.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SubtitleTrack {
    /// Subtitle cues in timeline order.
    pub cues: Vec<SubtitleCue>,
}

impl SubtitleTrack {
    /// Creates an empty [`SubtitleTrack`].
    pub const fn new() -> Self {
        Self { cues: Vec::new() }
    }

    /// Parses a `SubRip` (`.srt`) subtitle string.
    pub fn parse_srt(input: &str) -> Result<Self> {
        let normalized = input.trim_start_matches('\u{feff}').replace("\r\n", "\n");
        let mut cues = Vec::new();

        for block in normalized.split("\n\n") {
            let lines: Vec<&str> = block
                .lines()
                .map(str::trim_end)
                .filter(|l| !l.trim().is_empty())
                .collect();
            if lines.is_empty() {
                continue;
            }
            let ts_idx = if lines[0].contains("-->") {
                0
            } else if lines.len() > 1 && lines[1].contains("-->") {
                1
            } else {
                continue;
            };

            let (start_ms, end_ms) = parse_cue_range(lines[ts_idx], ',')?;
            let text = lines[ts_idx + 1..].join("\n");
            cues.push(SubtitleCue {
                start_ms,
                end_ms,
                text,
            });
        }

        cues.sort_by_key(|c| (c.start_ms, c.end_ms));
        Ok(Self { cues })
    }

    /// Parses a `WebVTT` (`.vtt`) subtitle string.
    pub fn parse_vtt(input: &str) -> Result<Self> {
        let normalized = input.trim_start_matches('\u{feff}').replace("\r\n", "\n");
        let mut blocks = normalized.split("\n\n");
        let Some(first) = blocks.next() else {
            return Err(MediaError::InvalidData("empty WebVTT input".to_owned()));
        };
        if !first.trim_start().starts_with("WEBVTT") {
            return Err(MediaError::InvalidData(
                "missing WEBVTT header signature".to_owned(),
            ));
        }

        let mut cues = Vec::new();
        for block in blocks {
            let trimmed = block.trim_start();
            if trimmed.is_empty() || trimmed.starts_with("NOTE") || trimmed.starts_with("STYLE") {
                continue;
            }
            let lines: Vec<&str> = block
                .lines()
                .map(str::trim_end)
                .filter(|l| !l.trim().is_empty())
                .collect();
            if lines.is_empty() {
                continue;
            }
            let ts_idx = if lines[0].contains("-->") {
                0
            } else if lines.len() > 1 && lines[1].contains("-->") {
                1
            } else {
                continue;
            };

            let (start_ms, end_ms) = parse_cue_range(lines[ts_idx], '.')?;
            let text = lines[ts_idx + 1..].join("\n");
            cues.push(SubtitleCue {
                start_ms,
                end_ms,
                text,
            });
        }

        cues.sort_by_key(|c| (c.start_ms, c.end_ms));
        Ok(Self { cues })
    }

    /// Serializes this track to `SubRip` (`.srt`) format.
    pub fn to_srt(&self) -> String {
        let mut out = String::new();
        for (idx, cue) in self.cues.iter().enumerate() {
            let _ = writeln!(out, "{}", idx + 1);
            let _ = writeln!(
                out,
                "{} --> {}",
                format_ts(cue.start_ms, ','),
                format_ts(cue.end_ms, ',')
            );
            let _ = writeln!(out, "{}", cue.text);
            out.push('\n');
        }
        out
    }

    /// Serializes this track to `WebVTT` (`.vtt`) format.
    pub fn to_vtt(&self) -> String {
        let mut out = String::from("WEBVTT\n\n");
        for cue in &self.cues {
            let _ = writeln!(
                out,
                "{} --> {}",
                format_ts(cue.start_ms, '.'),
                format_ts(cue.end_ms, '.')
            );
            let _ = writeln!(out, "{}", cue.text);
            out.push('\n');
        }
        out
    }

    /// Shifts all cue timestamps by `offset_ms` milliseconds (clamping at `0`).
    pub fn shift(&mut self, offset_ms: i64) {
        for cue in &mut self.cues {
            let s = i128::from(cue.start_ms)
                .saturating_add(i128::from(offset_ms))
                .max(0);
            let e = i128::from(cue.end_ms)
                .saturating_add(i128::from(offset_ms))
                .max(s);
            cue.start_ms = u64::try_from(s).unwrap_or(u64::MAX);
            cue.end_ms = u64::try_from(e).unwrap_or(u64::MAX);
        }
    }

    /// Returns a new [`SubtitleTrack`] containing cues overlapping `[start_ms, end_ms]`,
    /// clipped and rebased so `start_ms` becomes `0`.
    #[must_use]
    pub fn trim_range(&self, start_ms: u64, end_ms: u64) -> Self {
        if end_ms <= start_ms {
            return Self::new();
        }
        let cues = self
            .cues
            .iter()
            .filter_map(|cue| {
                let s = cue.start_ms.max(start_ms);
                let e = cue.end_ms.min(end_ms);
                (e > s).then(|| SubtitleCue {
                    start_ms: s - start_ms,
                    end_ms: e - start_ms,
                    text: cue.text.clone(),
                })
            })
            .collect();
        Self { cues }
    }

    /// Returns the first active cue at `time_ms` (`start_ms <= time_ms < end_ms`).
    pub fn cue_at(&self, time_ms: u64) -> Option<&SubtitleCue> {
        self.cues
            .iter()
            .find(|cue| cue.start_ms <= time_ms && time_ms < cue.end_ms)
    }
}

fn parse_cue_range(line: &str, default_sep: char) -> Result<(u64, u64)> {
    let Some((lhs, rhs)) = line.split_once("-->") else {
        return Err(MediaError::InvalidData(format!(
            "invalid subtitle cue range: {line}"
        )));
    };
    let start_str = lhs.trim();
    let end_str = rhs.split_whitespace().next().unwrap_or("").trim();
    let start_ms = parse_ts(start_str, default_sep)?;
    let end_ms = parse_ts(end_str, default_sep)?;
    if end_ms < start_ms {
        return Err(MediaError::InvalidData(format!(
            "subtitle cue end precedes start: {line}"
        )));
    }
    Ok((start_ms, end_ms))
}

fn parse_ts(raw: &str, _default_sep: char) -> Result<u64> {
    let normalized = raw.replace(',', ".");
    let Some((hms, ms_str)) = normalized.split_once('.') else {
        return Err(MediaError::InvalidData(format!(
            "invalid subtitle timestamp: {raw}"
        )));
    };
    let ms: u64 = ms_str
        .parse()
        .map_err(|_| MediaError::InvalidData(format!("invalid ms in timestamp: {raw}")))?;
    if ms >= 1000 {
        return Err(MediaError::InvalidData(format!(
            "subtitle milliseconds out of range: {raw}"
        )));
    }
    let parts: Vec<&str> = hms.split(':').collect();
    let (hours, minutes, seconds) = match parts.as_slice() {
        [m, s] => (0_u64, parse_u64(m, raw)?, parse_u64(s, raw)?),
        [h, m, s] => (parse_u64(h, raw)?, parse_u64(m, raw)?, parse_u64(s, raw)?),
        _ => {
            return Err(MediaError::InvalidData(format!(
                "invalid subtitle HH:MM:SS component: {raw}"
            )));
        }
    };
    Ok(hours
        .saturating_mul(3_600_000)
        .saturating_add(minutes.saturating_mul(60_000))
        .saturating_add(seconds.saturating_mul(1_000))
        .saturating_add(ms))
}

fn parse_u64(part: &str, raw: &str) -> Result<u64> {
    part.parse()
        .map_err(|_| MediaError::InvalidData(format!("invalid integer in timestamp: {raw}")))
}

fn format_ts(total_ms: u64, sep: char) -> String {
    let hours = total_ms / 3_600_000;
    let minutes = (total_ms / 60_000) % 60;
    let seconds = (total_ms / 1_000) % 60;
    let millis = total_ms % 1_000;
    format!("{hours:02}:{minutes:02}:{seconds:02}{sep}{millis:03}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn srt_roundtrip_shift_and_trim() {
        let srt = "\u{feff}1\r\n00:00:01,500 --> 00:00:03,000\r\nHello world\r\n\r\n2\r\n00:00:05,000 --> 00:00:07,250\r\nLine 1\r\nLine 2\r\n";
        let mut track = SubtitleTrack::parse_srt(srt).expect("parse srt");
        assert_eq!(track.cues.len(), 2);
        assert_eq!(
            track.cue_at(2000).map(|c| c.text.as_str()),
            Some("Hello world")
        );
        assert!(track.cue_at(4000).is_none());

        let re_srt = track.to_srt();
        assert_eq!(SubtitleTrack::parse_srt(&re_srt).expect("reparsed"), track);

        let trimmed = track.trim_range(2000, 6000);
        assert_eq!(trimmed.cues.len(), 2);
        assert_eq!(trimmed.cues[0].start_ms, 0);
        assert_eq!(trimmed.cues[0].end_ms, 1000);
        assert_eq!(trimmed.cues[1].start_ms, 3000);
        assert_eq!(trimmed.cues[1].end_ms, 4000);

        track.shift(-2000);
        assert_eq!(track.cues[0].start_ms, 0);
        assert_eq!(track.cues[0].end_ms, 1000);
    }

    #[test]
    fn vtt_parse_and_serialize_handles_notes_and_short_timestamps() {
        let vtt = "WEBVTT\n\nNOTE comment\n\n00:02.500 --> 00:05.000 align:start\nHi VTT\n";
        let track = SubtitleTrack::parse_vtt(vtt).expect("parse vtt");
        assert_eq!(track.cues.len(), 1);
        assert_eq!(track.cues[0].start_ms, 2500);
        assert_eq!(track.cues[0].end_ms, 5000);
        let out = track.to_vtt();
        assert!(out.starts_with("WEBVTT\n\n"));
        assert!(out.contains("00:00:02.500 --> 00:00:05.000"));
        assert!(SubtitleTrack::parse_vtt("NOT VTT").is_err());
    }
}
