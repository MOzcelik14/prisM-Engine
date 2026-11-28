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
