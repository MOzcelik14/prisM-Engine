//! Container format probing types.

/// Confidence level of a container format probe against header bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ProbeConfidence {
    /// Header does not match this format.
    None,
    /// Weak heuristic match.
    Low,
    /// Strong signature match (e.g., ISO BMFF `ftyp` box).
    High,
}

/// Result of probing a byte prefix for a container format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeResult {
    /// Short canonical format name (e.g., `"mp4"`).
    pub format_name: &'static str,
    /// Match confidence.
    pub confidence: ProbeConfidence,
}

/// Probes a header byte slice for ISO BMFF (MP4/MOV) container signatures.
pub fn probe_mp4(header: &[u8]) -> ProbeResult {
    if header.len() >= 8 {
        let box_type = &header[4..8];
        if box_type == b"ftyp" {
            let format_name = if header.len() >= 12 && &header[8..12] == b"qt  " {
                "mov"
            } else {
                "mp4"
            };
            return ProbeResult {
                format_name,
                confidence: ProbeConfidence::High,
            };
        }
        if matches!(box_type, b"moov" | b"mdat" | b"free" | b"skip" | b"wide") {
            return ProbeResult {
                format_name: "mp4",
                confidence: ProbeConfidence::Low,
            };
        }
    }
    ProbeResult {
        format_name: "mp4",
        confidence: ProbeConfidence::None,
    }
}

/// Probes a header byte slice for EBML / Matroska / `WebM` container signatures.
pub fn probe_mkv(header: &[u8]) -> ProbeResult {
    if header.len() >= 4 && header[..4] == [0x1A, 0x45, 0xDF, 0xA3] {
        let format_name = if header.windows(4).any(|w| w == b"webm") {
            "webm"
        } else {
            "matroska"
        };
        return ProbeResult {
            format_name,
            confidence: ProbeConfidence::High,
        };
    }
    ProbeResult {
        format_name: "matroska",
        confidence: ProbeConfidence::None,
    }
}

/// Probes a header byte slice across all built-in container formats (MP4/MOV and MKV/`WebM`).
pub fn probe_container(header: &[u8]) -> ProbeResult {
    let mp4 = probe_mp4(header);
    let mkv = probe_mkv(header);
    if mkv.confidence > mp4.confidence {
        mkv
    } else {
        mp4
    }
}
