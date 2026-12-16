//! Platform hardware acceleration discovery and capability descriptors.
//!
//! Provides lightweight runtime probing for GPU/ASIC video decode & encode
//! backends (VA-API, NVDEC/NVENC, `VideoToolbox`, D3D11VA) without requiring
//! compile-time C/FFI library linkage.

use media_core::CodecId;

/// Platform hardware video acceleration backend kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HardwareAccelKind {
    /// Linux Video Acceleration API (Intel/AMD/Mesa `/dev/dri/renderD*`).
    VaApi,
    /// NVIDIA NVDEC / NVENC (`/dev/nvidia*` or Windows driver).
    Nvdec,
    /// Apple `VideoToolbox` (macOS / iOS).
    VideoToolbox,
    /// Microsoft Direct3D 11 Video Acceleration (Windows).
    D3d11Va,
}

impl HardwareAccelKind {
    /// Returns a human-readable backend identifier.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::VaApi => "vaapi",
            Self::Nvdec => "nvdec",
            Self::VideoToolbox => "videotoolbox",
            Self::D3d11Va => "d3d11va",
        }
    }
}

/// Runtime-probed hardware acceleration backend summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HardwareBackendInfo {
    /// Acceleration API kind.
    pub kind: HardwareAccelKind,
    /// Human-readable backend name.
    pub name: &'static str,
    /// Video codecs typically accelerated by this backend.
    pub decode_codecs: Vec<CodecId>,
    /// Video codecs typically encodable by this backend.
    pub encode_codecs: Vec<CodecId>,
}

/// Probes the current host OS/devices for likely available hardware video acceleration backends.
///
/// This probe is non-intrusive (no GPU context creation or FFI calls) and safe to call
/// in headless/CI environments.
pub fn probe_hardware_backends() -> Vec<HardwareBackendInfo> {
    let mut backends = Vec::new();
    let common_decode = vec![CodecId::H264, CodecId::H265, CodecId::Vp9, CodecId::Av1];
    let common_encode = vec![CodecId::H264, CodecId::H265];

    #[cfg(target_os = "linux")]
    {
        let has_dri_render =
            (128_u16..136).any(|n| std::path::Path::new(&format!("/dev/dri/renderD{n}")).exists());
        if has_dri_render {
            backends.push(HardwareBackendInfo {
                kind: HardwareAccelKind::VaApi,
                name: "Linux VA-API",
                decode_codecs: common_decode.clone(),
                encode_codecs: common_encode.clone(),
            });
        }
        if std::path::Path::new("/dev/nvidia0").exists() {
            backends.push(HardwareBackendInfo {
                kind: HardwareAccelKind::Nvdec,
                name: "NVIDIA NVDEC/NVENC",
                decode_codecs: common_decode.clone(),
                encode_codecs: common_encode.clone(),
            });
        }
    }

    #[cfg(target_os = "macos")]
    {
        backends.push(HardwareBackendInfo {
            kind: HardwareAccelKind::VideoToolbox,
            name: "Apple VideoToolbox",
            decode_codecs: common_decode.clone(),
            encode_codecs: common_encode.clone(),
        });
    }

    #[cfg(target_os = "windows")]
    {
        backends.push(HardwareBackendInfo {
            kind: HardwareAccelKind::D3d11Va,
            name: "Windows D3D11VA",
            decode_codecs: common_decode,
            encode_codecs: common_encode,
        });
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    let _ = (common_decode, common_encode);

    backends
}

#[cfg(test)]
mod tests {
    use media_core::{CodecId, CodecParameters, MediaError};

    use super::*;
    use crate::{CodecCapabilities, CodecDescriptor, CodecRegistry, register_builtin_decoders};

    #[test]
    fn probe_hardware_backends_runs_safely_and_lists_valid_descriptors() {
        let backends = probe_hardware_backends();
        for b in &backends {
            assert_ne!(b.name, "");
            assert_ne!(b.kind.as_str(), "");
            assert_ne!(b.decode_codecs, []);
        }
    }

    #[test]
    fn registry_prefers_hardware_and_falls_back_to_software() {
        let mut reg = CodecRegistry::new();
        register_builtin_decoders(&mut reg);

        assert!(!reg.supports_hardware_decoder(&CodecId::H264));

        // Register a failing hardware backend; prefer_hardware=true should fall back to software.
        reg.register_decoder(
            CodecDescriptor {
                codec_id: CodecId::H264,
                implementation_name: "test-hw-failing",
                capabilities: CodecCapabilities {
                    decode: true,
                    encode: false,
                    hardware_accelerated: true,
                },
            },
            Box::new(|_| Err(MediaError::CodecError("no gpu context".to_owned()))),
        );
        assert!(reg.supports_hardware_decoder(&CodecId::H264));

        let dec = reg
            .create_decoder_with_preference(&CodecParameters::new(CodecId::H264), true)
            .expect("falls back to builtin software H264 decoder");
        assert_eq!(dec.codec_id(), CodecId::H264);
    }
}
