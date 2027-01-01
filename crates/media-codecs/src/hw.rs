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

/// Detailed VA-API render node capability descriptor on Linux.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaApiDeviceInfo {
    /// DRM render node path (e.g. `/dev/dri/renderD128`).
    pub device_path: String,
    /// Optional driver version string reported by `vainfo`.
    pub driver: Option<String>,
    /// Video codecs with `VAEntrypointVLD` decode support.
    pub decode_codecs: Vec<CodecId>,
    /// Video codecs with `VAEntrypointEncSlice*` encode support.
    pub encode_codecs: Vec<CodecId>,
}

/// Parses `vainfo` stdout/stderr text into `(driver, decode_codecs, encode_codecs)`.
pub fn parse_vainfo_output(text: &str) -> (Option<String>, Vec<CodecId>, Vec<CodecId>) {
    let mut driver = None;
    let mut decode_codecs = Vec::new();
    let mut encode_codecs = Vec::new();

    for raw in text.lines() {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix("vainfo: Driver version:") {
            let d = rest.trim();
            if !d.is_empty() {
                driver = Some(d.to_owned());
            }
            continue;
        }
        let Some((profile_raw, ep_raw)) = line.split_once(':') else {
            continue;
        };
        let profile = profile_raw.trim();
        let ep = ep_raw.trim();
        let codec = if profile.starts_with("VAProfileH264") {
            Some(CodecId::H264)
        } else if profile.starts_with("VAProfileHEVC") {
            Some(CodecId::H265)
        } else if profile.starts_with("VAProfileVP9") {
            Some(CodecId::Vp9)
        } else if profile.starts_with("VAProfileAV1") {
            Some(CodecId::Av1)
        } else {
            None
        };
        let Some(codec_id) = codec else {
            continue;
        };
        if ep == "VAEntrypointVLD" && !decode_codecs.contains(&codec_id) {
            decode_codecs.push(codec_id);
        } else if ep.starts_with("VAEntrypointEncSlice") && !encode_codecs.contains(&codec_id) {
            encode_codecs.push(codec_id);
        }
    }

    (driver, decode_codecs, encode_codecs)
}

/// Enumerates Linux DRM render nodes (`/dev/dri/renderD128..135`) and queries
/// `vainfo` when installed to report accurate per-device decode/encode codecs.
pub fn probe_vaapi_devices() -> Vec<VaApiDeviceInfo> {
    #[cfg(not(target_os = "linux"))]
    {
        Vec::new()
    }
    #[cfg(target_os = "linux")]
    {
        let mut devices = Vec::new();
        for n in 128_u16..136 {
            let device_path = format!("/dev/dri/renderD{n}");
            if !std::path::Path::new(&device_path).exists() {
                continue;
            }
            let (driver, decode_codecs, encode_codecs) = std::process::Command::new("vainfo")
                .args(["--display", "drm", "--device", &device_path])
                .output()
                .ok()
                .filter(|out| out.status.success())
                .map_or_else(
                    || (None, Vec::new(), Vec::new()),
                    |out| {
                        let combined = format!(
                            "{}\n{}",
                            String::from_utf8_lossy(&out.stdout),
                            String::from_utf8_lossy(&out.stderr)
                        );
                        parse_vainfo_output(&combined)
                    },
                );
            devices.push(VaApiDeviceInfo {
                device_path,
                driver,
                decode_codecs,
                encode_codecs,
            });
        }
        devices
    }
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
        let vaapi_devices = probe_vaapi_devices();
        if !vaapi_devices.is_empty() {
            let mut decode_codecs = Vec::new();
            let mut encode_codecs = Vec::new();
            for dev in &vaapi_devices {
                for c in &dev.decode_codecs {
                    if !decode_codecs.contains(c) {
                        decode_codecs.push(c.clone());
                    }
                }
                for c in &dev.encode_codecs {
                    if !encode_codecs.contains(c) {
                        encode_codecs.push(c.clone());
                    }
                }
            }
            if decode_codecs.is_empty() {
                decode_codecs.clone_from(&common_decode);
            }
            if encode_codecs.is_empty() {
                encode_codecs.clone_from(&common_encode);
            }
            backends.push(HardwareBackendInfo {
                kind: HardwareAccelKind::VaApi,
                name: "Linux VA-API",
                decode_codecs,
                encode_codecs,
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

    #[test]
    fn parse_vainfo_output_extracts_driver_and_lp_encode_profiles() {
        let sample = "\
vainfo: Driver version: Intel iHD driver - 24.1.0\n\
      VAProfileH264Main               :\tVAEntrypointVLD\n\
      VAProfileH264Main               :\tVAEntrypointEncSliceLP\n\
      VAProfileHEVCMain               :\tVAEntrypointVLD\n\
      VAProfileVP9Profile0            :\tVAEntrypointVLD\n\
      VAProfileVP9Profile0            :\tVAEntrypointEncSliceLP\n\
      VAProfileAV1Profile0            :\tVAEntrypointVLD\n";
        let (driver, dec, enc) = parse_vainfo_output(sample);
        assert_eq!(driver.as_deref(), Some("Intel iHD driver - 24.1.0"));
        assert_eq!(
            dec,
            vec![CodecId::H264, CodecId::H265, CodecId::Vp9, CodecId::Av1]
        );
        assert_eq!(enc, vec![CodecId::H264, CodecId::Vp9]);
    }
}
