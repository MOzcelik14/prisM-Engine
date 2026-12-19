//! Optional native Linux VA-API (`libva` + `libva-drm`) hardware acceleration backend.
//!
//! Enabled via the `vaapi` Cargo feature on Linux. Provides safe RAII wrappers around
//! `VADisplay`, `VAConfigID`, and `VASurfaceID` directly over `libva-drm` with zero
//! subprocess calls (`vainfo`/`ffmpeg`).

#![allow(unsafe_code)]

use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
use std::fs::OpenOptions;
use std::os::fd::AsRawFd;
use std::path::Path;
use std::ptr;

use media_core::{CodecId, MediaError, Result};

type VaDisplay = *mut c_void;
type VaStatus = c_int;
type VaConfigId = c_uint;
type VaSurfaceId = c_uint;
type VaProfile = c_int;
type VaEntrypoint = c_int;

const VA_STATUS_SUCCESS: VaStatus = 0;

/// Sentinel value returned by VA-API for invalid IDs (`VA_INVALID_ID`).
pub const VA_INVALID_ID: u32 = u32::MAX;

/// `VA_RT_FORMAT_YUV420` (8-bit 4:2:0 planar / NV12).
pub const VA_RT_FORMAT_YUV420: c_uint = 0x0000_0001;

/// `VAEntrypointVLD` (variable-length decode / hardware decoding).
pub const VA_ENTRYPOINT_VLD: VaEntrypoint = 1;
/// `VAEntrypointEncSlice` (hardware slice-level encoding).
pub const VA_ENTRYPOINT_ENC_SLICE: VaEntrypoint = 6;
/// `VAEntrypointEncSliceLP` (low-power hardware slice-level encoding).
pub const VA_ENTRYPOINT_ENC_SLICE_LP: VaEntrypoint = 8;

/// `VAProfileH264Main`.
pub const VA_PROFILE_H264_MAIN: VaProfile = 6;
/// `VAProfileH264High`.
pub const VA_PROFILE_H264_HIGH: VaProfile = 7;
/// `VAProfileHEVCMain`.
pub const VA_PROFILE_HEVC_MAIN: VaProfile = 17;
/// `VAProfileHEVCMain10`.
pub const VA_PROFILE_HEVC_MAIN10: VaProfile = 18;
/// `VAProfileVP9Profile0`.
pub const VA_PROFILE_VP9_PROFILE0: VaProfile = 19;
/// `VAProfileAV1Profile0`.
pub const VA_PROFILE_AV1_PROFILE0: VaProfile = 32;

#[repr(C)]
struct VaConfigAttrib {
    attrib_type: c_int,
    value: c_uint,
}

#[link(name = "va-drm")]
unsafe extern "C" {
    fn vaGetDisplayDRM(fd: c_int) -> VaDisplay;
}

#[link(name = "va")]
unsafe extern "C" {
    fn vaInitialize(
        dpy: VaDisplay,
        major_version: *mut c_int,
        minor_version: *mut c_int,
    ) -> VaStatus;
    fn vaTerminate(dpy: VaDisplay) -> VaStatus;
    fn vaErrorStr(error_status: VaStatus) -> *const c_char;
    fn vaQueryVendorString(dpy: VaDisplay) -> *const c_char;
    fn vaMaxNumProfiles(dpy: VaDisplay) -> c_int;
    fn vaQueryConfigProfiles(
        dpy: VaDisplay,
        profile_list: *mut VaProfile,
        num_profiles: *mut c_int,
    ) -> VaStatus;
    fn vaMaxNumEntrypoints(dpy: VaDisplay) -> c_int;
    fn vaQueryConfigEntrypoints(
        dpy: VaDisplay,
        profile: VaProfile,
        entrypoint_list: *mut VaEntrypoint,
        num_entrypoints: *mut c_int,
    ) -> VaStatus;
    fn vaCreateConfig(
        dpy: VaDisplay,
        profile: VaProfile,
        entrypoint: VaEntrypoint,
        attrib_list: *mut VaConfigAttrib,
        num_attribs: c_int,
        config_id: *mut VaConfigId,
    ) -> VaStatus;
    fn vaDestroyConfig(dpy: VaDisplay, config_id: VaConfigId) -> VaStatus;
    fn vaCreateSurfaces(
        dpy: VaDisplay,
        format: c_uint,
        width: c_uint,
        height: c_uint,
        surfaces: *mut VaSurfaceId,
        num_surfaces: c_uint,
        attrib_list: *mut c_void,
        num_attribs: c_uint,
    ) -> VaStatus;
    fn vaDestroySurfaces(
        dpy: VaDisplay,
        surfaces: *mut VaSurfaceId,
        num_surfaces: c_int,
    ) -> VaStatus;
}

fn va_err(op: &str, status: VaStatus) -> MediaError {
    // SAFETY: `vaErrorStr` returns a static NUL-terminated C string.
    let msg = unsafe {
        let ptr = vaErrorStr(status);
        if ptr.is_null() {
            "unknown VA-API error".to_owned()
        } else {
            CStr::from_ptr(ptr).to_string_lossy().into_owned()
        }
    };
    MediaError::CodecError(format!("{op} failed (VAStatus={status}): {msg}"))
}

fn profile_to_codec(profile: VaProfile) -> Option<CodecId> {
    match profile {
        VA_PROFILE_H264_MAIN | VA_PROFILE_H264_HIGH => Some(CodecId::H264),
        VA_PROFILE_HEVC_MAIN | VA_PROFILE_HEVC_MAIN10 => Some(CodecId::H265),
        VA_PROFILE_VP9_PROFILE0 => Some(CodecId::Vp9),
        VA_PROFILE_AV1_PROFILE0 => Some(CodecId::Av1),
        _ => None,
    }
}

/// Safe RAII wrapper around an initialized Linux VA-API DRM display (`VADisplay`).
pub struct VaApiDisplay {
    // Keep the underlying DRM render node file descriptor open for the display lifetime.
    _drm_file: std::fs::File,
    display: VaDisplay,
    major: c_int,
    minor: c_int,
    vendor: String,
    device_path: String,
}

// SAFETY: `VADisplay` handles are owned exclusively by `VaApiDisplay` and only accessed
// through `&self` / `&mut self` synchronization rules.
unsafe impl Send for VaApiDisplay {}

impl VaApiDisplay {
    /// Opens and initializes a VA-API display on a DRM render node (e.g. `/dev/dri/renderD128`).
    pub fn open(device_path: impl AsRef<Path>) -> Result<Self> {
        let path = device_path.as_ref();
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        // SAFETY: `file` remains owned inside `Self` and alive until after `vaTerminate`.
        let display = unsafe { vaGetDisplayDRM(file.as_raw_fd()) };
        if display.is_null() {
            return Err(MediaError::CodecError(format!(
                "vaGetDisplayDRM returned null for {}",
                path.display()
            )));
        }

        let mut major: c_int = 0;
        let mut minor: c_int = 0;
        // SAFETY: `display` is valid and pointers point to writable stack locals.
        let status = unsafe { vaInitialize(display, &raw mut major, &raw mut minor) };
        if status != VA_STATUS_SUCCESS {
            return Err(va_err("vaInitialize", status));
        }

        // SAFETY: `display` is initialized; `vaQueryVendorString` returns a driver-owned string.
        let vendor = unsafe {
            let ptr = vaQueryVendorString(display);
            if ptr.is_null() {
                String::new()
            } else {
                CStr::from_ptr(ptr).to_string_lossy().into_owned()
            }
        };

        Ok(Self {
            _drm_file: file,
            display,
            major,
            minor,
            vendor,
            device_path: path.display().to_string(),
        })
    }

    /// Opens the first working Linux DRM render node (`/dev/dri/renderD128..135`).
    pub fn open_default() -> Result<Self> {
        let mut last_err = MediaError::CodecError("no /dev/dri/renderD* device found".to_owned());
        for idx in 128_u16..136 {
            let path = format!("/dev/dri/renderD{idx}");
            if !Path::new(&path).exists() {
                continue;
            }
            match Self::open(&path) {
                Ok(dpy) => return Ok(dpy),
                Err(err) => last_err = err,
            }
        }
        Err(last_err)
    }

    /// Returns the initialized VA-API `(major, minor)` version.
    pub const fn version(&self) -> (i32, i32) {
        (self.major, self.minor)
    }

    /// Returns the driver vendor string reported by `vaQueryVendorString`.
    pub fn vendor(&self) -> &str {
        &self.vendor
    }

    /// Returns the DRM render node path used by this display.
    pub fn device_path(&self) -> &str {
        &self.device_path
    }

    /// Queries all supported `(VAProfile, Vec<VAEntrypoint>)` pairs directly from `libva`.
    pub fn query_profiles(&self) -> Result<Vec<(VaProfile, Vec<VaEntrypoint>)>> {
        // SAFETY: `self.display` is initialized.
        let max_profiles = unsafe { vaMaxNumProfiles(self.display) };
        let max_ep = unsafe { vaMaxNumEntrypoints(self.display) };
        if max_profiles <= 0 || max_ep <= 0 {
            return Ok(Vec::new());
        }

        let mut profiles = vec![0 as VaProfile; usize::try_from(max_profiles).unwrap_or(0)];
        let mut num_profiles: c_int = 0;
        // SAFETY: `profiles` has capacity `max_profiles`.
        let status = unsafe {
            vaQueryConfigProfiles(self.display, profiles.as_mut_ptr(), &raw mut num_profiles)
        };
        if status != VA_STATUS_SUCCESS {
            return Err(va_err("vaQueryConfigProfiles", status));
        }
        let count = usize::try_from(num_profiles.max(0))
            .unwrap_or(0)
            .min(profiles.len());
        profiles.truncate(count);

        let mut out = Vec::with_capacity(profiles.len());
        for profile in profiles {
            let mut eps = vec![0 as VaEntrypoint; usize::try_from(max_ep).unwrap_or(0)];
            let mut num_ep: c_int = 0;
            // SAFETY: `eps` has capacity `max_ep`.
            let ep_status = unsafe {
                vaQueryConfigEntrypoints(self.display, profile, eps.as_mut_ptr(), &raw mut num_ep)
            };
            if ep_status != VA_STATUS_SUCCESS {
                continue;
            }
            let ep_count = usize::try_from(num_ep.max(0)).unwrap_or(0).min(eps.len());
            eps.truncate(ep_count);
            out.push((profile, eps));
        }
        Ok(out)
    }

    /// Returns deduplicated `(decode_codecs, encode_codecs)` supported by this GPU device.
    pub fn query_codec_support(&self) -> Result<(Vec<CodecId>, Vec<CodecId>)> {
        let mut decode = Vec::new();
        let mut encode = Vec::new();
        for (profile, eps) in self.query_profiles()? {
            let Some(codec) = profile_to_codec(profile) else {
                continue;
            };
            if eps.contains(&VA_ENTRYPOINT_VLD) && !decode.contains(&codec) {
                decode.push(codec.clone());
            }
            if (eps.contains(&VA_ENTRYPOINT_ENC_SLICE) || eps.contains(&VA_ENTRYPOINT_ENC_SLICE_LP))
                && !encode.contains(&codec)
            {
                encode.push(codec);
            }
        }
        Ok((decode, encode))
    }

    /// Creates a RAII [`VaApiConfig`] for `(profile, entrypoint)`.
    pub fn create_config(
        &self,
        profile: VaProfile,
        entrypoint: VaEntrypoint,
    ) -> Result<VaApiConfig<'_>> {
        let mut config_id: VaConfigId = 0;
        // SAFETY: `self.display` is valid; `attrib_list` may be null with `num_attribs == 0`.
        let status = unsafe {
            vaCreateConfig(
                self.display,
                profile,
                entrypoint,
                ptr::null_mut(),
                0,
                &raw mut config_id,
            )
        };
        if status != VA_STATUS_SUCCESS {
            return Err(va_err("vaCreateConfig", status));
        }
        Ok(VaApiConfig {
            display: self,
            config_id,
        })
    }

    /// Allocates `count` GPU `NV12` (`VA_RT_FORMAT_YUV420`) surfaces of size `width x height`.
    pub fn create_surfaces(
        &self,
        width: u32,
        height: u32,
        count: usize,
    ) -> Result<VaApiSurfaces<'_>> {
        if width == 0 || height == 0 || count == 0 {
            return Err(MediaError::InvalidDimensions { width, height });
        }
        let mut surfaces = vec![0 as VaSurfaceId; count];
        let count_u32 = u32::try_from(count).unwrap_or(u32::MAX);
        // SAFETY: `surfaces` has exact length `count`.
        let status = unsafe {
            vaCreateSurfaces(
                self.display,
                VA_RT_FORMAT_YUV420,
                width,
                height,
                surfaces.as_mut_ptr(),
                count_u32,
                ptr::null_mut(),
                0,
            )
        };
        if status != VA_STATUS_SUCCESS {
            return Err(va_err("vaCreateSurfaces", status));
        }
        Ok(VaApiSurfaces {
            display: self,
            surfaces,
        })
    }
}

impl Drop for VaApiDisplay {
    fn drop(&mut self) {
        if !self.display.is_null() {
            // SAFETY: `self.display` was initialized successfully and `_drm_file` is still open.
            let _ = unsafe { vaTerminate(self.display) };
            self.display = ptr::null_mut();
        }
    }
}

/// Safe RAII wrapper around a VA-API `VAConfigID`.
pub struct VaApiConfig<'a> {
    display: &'a VaApiDisplay,
    config_id: VaConfigId,
}

impl VaApiConfig<'_> {
    /// Returns the raw `VAConfigID`.
    pub const fn raw_id(&self) -> u32 {
        self.config_id
    }
}

impl Drop for VaApiConfig<'_> {
    fn drop(&mut self) {
        // SAFETY: `self.display` outlives `self` and `config_id` was created by `vaCreateConfig`.
        let _ = unsafe { vaDestroyConfig(self.display.display, self.config_id) };
    }
}

/// Safe RAII wrapper around a batch of GPU `VASurfaceID`s (`VA_RT_FORMAT_YUV420`).
pub struct VaApiSurfaces<'a> {
    display: &'a VaApiDisplay,
    surfaces: Vec<VaSurfaceId>,
}

impl VaApiSurfaces<'_> {
    /// Returns the slice of allocated `VASurfaceID`s.
    pub fn ids(&self) -> &[u32] {
        &self.surfaces
    }
}

impl Drop for VaApiSurfaces<'_> {
    fn drop(&mut self) {
        if !self.surfaces.is_empty() {
            let count = c_int::try_from(self.surfaces.len()).unwrap_or(0);
            // SAFETY: `self.display` outlives `self` and `surfaces` are valid IDs.
            let _ = unsafe {
                vaDestroySurfaces(self.display.display, self.surfaces.as_mut_ptr(), count)
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vaapi_opens_drm_device_queries_codecs_and_allocates_surface() {
        let Ok(dpy) = VaApiDisplay::open_default() else {
            // Skip gracefully on headless runners without accessible DRM render nodes.
            return;
        };
        assert!(dpy.version().0 >= 1);
        assert_ne!(dpy.vendor(), "");

        let (dec, enc) = dpy.query_codec_support().expect("query_codec_support");
        assert!(
            dec.contains(&CodecId::H264),
            "expected H.264 VLD on {}, got dec={dec:?} enc={enc:?}",
            dpy.vendor()
        );

        let cfg = dpy
            .create_config(VA_PROFILE_H264_MAIN, VA_ENTRYPOINT_VLD)
            .expect("create H264 VLD config");
        assert_ne!(cfg.raw_id(), VA_INVALID_ID);

        let surfaces = dpy.create_surfaces(128, 128, 2).expect("create surfaces");
        assert_eq!(surfaces.ids().len(), 2);
        assert!(surfaces.ids().iter().all(|&id| id != VA_INVALID_ID));
    }
}
