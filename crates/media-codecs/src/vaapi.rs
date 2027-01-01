//! Optional native Linux VA-API (`libva` + `libva-drm`) hardware acceleration backend.
//!
//! Enabled via the `vaapi` Cargo feature on Linux. Provides safe RAII wrappers around
//! `VADisplay`, `VAConfigID`, and `VASurfaceID` directly over `libva-drm` with zero
//! subprocess calls (`vainfo`/`ffmpeg`).

#![allow(unsafe_code)]

use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
use std::fs::OpenOptions;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;
use std::ptr;
use std::sync::Mutex;

/// Serializes `vaInitialize`/`vaTerminate` across threads so drivers with global
/// singleton contexts (e.g. Intel `iHD_drv_video.so` / `igdgmm`) never race on init/teardown.
static VA_LIFECYCLE_LOCK: Mutex<()> = Mutex::new(());

use media_core::{CodecId, FrameInfo, MediaError, Result, TimeBase};
use media_video::{PixelFormat, VideoFrame};

type VaDisplay = *mut c_void;
type VaStatus = c_int;
type VaConfigId = c_uint;
type VaContextId = c_uint;
type VaSurfaceId = c_uint;
type VaBufferId = c_uint;
type VaImageId = c_uint;
type VaProfile = c_int;
type VaEntrypoint = c_int;

const VA_STATUS_SUCCESS: VaStatus = 0;

/// Sentinel value returned by VA-API for invalid IDs (`VA_INVALID_ID`).
pub const VA_INVALID_ID: u32 = u32::MAX;

/// `VA_PROGRESSIVE` flag for `vaCreateContext`.
pub const VA_PROGRESSIVE: c_int = 0x1;

/// `VA_FOURCC_NV12` pixel format identifier.
pub const VA_FOURCC_NV12: u32 = u32::from_le_bytes(*b"NV12");

/// `VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2` memory type for `vaExportSurfaceHandle`.
pub const VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2: u32 = 0x4000_0000;

/// Export surface to be read by an external API (`VA_EXPORT_SURFACE_READ_ONLY`).
pub const VA_EXPORT_SURFACE_READ_ONLY: u32 = 0x0001;

/// Export surface with separate layers per plane (`VA_EXPORT_SURFACE_SEPARATE_LAYERS`).
pub const VA_EXPORT_SURFACE_SEPARATE_LAYERS: u32 = 0x0004;

/// Export surface with composed layers (`VA_EXPORT_SURFACE_COMPOSED_LAYERS`).
pub const VA_EXPORT_SURFACE_COMPOSED_LAYERS: u32 = 0x0008;

/// `VABufferType` constants used for hardware picture submission.
pub const VA_BUFFER_PICTURE_PARAMETER: c_int = 0;
/// `VAIQMatrixBufferType`.
pub const VA_BUFFER_IQ_MATRIX: c_int = 1;
/// `VASliceParameterBufferType`.
pub const VA_BUFFER_SLICE_PARAMETER: c_int = 4;
/// `VASliceDataBufferType`.
pub const VA_BUFFER_SLICE_DATA: c_int = 5;
/// `VAEncCodedBufferType`.
pub const VA_BUFFER_ENC_CODED: c_int = 21;
/// `VAEncSequenceParameterBufferType`.
pub const VA_BUFFER_ENC_SEQUENCE_PARAMETER: c_int = 22;
/// `VAEncPictureParameterBufferType`.
pub const VA_BUFFER_ENC_PICTURE_PARAMETER: c_int = 23;
/// `VAEncSliceParameterBufferType`.
pub const VA_BUFFER_ENC_SLICE_PARAMETER: c_int = 24;
/// `VAEncPackedHeaderParameterBufferType`.
pub const VA_BUFFER_ENC_PACKED_HEADER_PARAMETER: c_int = 25;
/// `VAEncPackedHeaderDataBufferType`.
pub const VA_BUFFER_ENC_PACKED_HEADER_DATA: c_int = 26;
/// `VAEncMiscParameterBufferType`.
pub const VA_BUFFER_ENC_MISC_PARAMETER: c_int = 27;

/// `VAConfigAttribRTFormat`.
pub const VA_CONFIG_ATTRIB_RT_FORMAT: c_int = 0;
/// `VAConfigAttribRateControl`.
pub const VA_CONFIG_ATTRIB_RATE_CONTROL: c_int = 5;
/// `VAConfigAttribEncPackedHeaders`.
pub const VA_CONFIG_ATTRIB_ENC_PACKED_HEADERS: c_int = 10;

/// `VA_RC_CBR`.
pub const VA_RC_CBR: c_uint = 2;
/// `VA_RC_VBR`.
pub const VA_RC_VBR: c_uint = 4;
/// `VA_RC_CQP`.
pub const VA_RC_CQP: c_uint = 16;

/// `VA_ENC_PACKED_HEADER_SEQUENCE`.
pub const VA_ENC_PACKED_HEADER_SEQUENCE: c_uint = 1;
/// `VA_ENC_PACKED_HEADER_PICTURE`.
pub const VA_ENC_PACKED_HEADER_PICTURE: c_uint = 2;
/// `VA_ENC_PACKED_HEADER_SLICE`.
pub const VA_ENC_PACKED_HEADER_SLICE: c_uint = 4;

const VA_PADDING_LOW: usize = 4;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct VaImageFormat {
    fourcc: u32,
    byte_order: u32,
    bits_per_pixel: u32,
    depth: u32,
    red_mask: u32,
    green_mask: u32,
    blue_mask: u32,
    alpha_mask: u32,
    va_reserved: [u32; VA_PADDING_LOW],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct VaImage {
    image_id: VaImageId,
    format: VaImageFormat,
    buf: VaBufferId,
    width: u16,
    height: u16,
    data_size: u32,
    num_planes: u32,
    pitches: [u32; 3],
    offsets: [u32; 3],
    num_palette_entries: i32,
    entry_bytes: i32,
    component_order: [i8; 4],
    va_reserved: [u32; VA_PADDING_LOW],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct VaDrmPrimeObject {
    fd: c_int,
    size: u32,
    drm_format_modifier: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct VaDrmPrimeLayer {
    drm_format: u32,
    num_planes: u32,
    object_index: [u32; 4],
    offset: [u32; 4],
    pitch: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct VaDrmPrimeSurfaceDescriptor {
    fourcc: u32,
    width: u32,
    height: u32,
    num_objects: u32,
    objects: [VaDrmPrimeObject; 4],
    num_layers: u32,
    layers: [VaDrmPrimeLayer; 4],
}

const _: () = {
    assert!(std::mem::size_of::<VaDrmPrimeObject>() == 16);
    assert!(std::mem::size_of::<VaDrmPrimeLayer>() == 56);
    assert!(std::mem::size_of::<VaDrmPrimeSurfaceDescriptor>() == 312);
};

/// Backing DRM PRIME object returned by [`VaApiDisplay::export_surface_dmabuf`].
///
/// Owns the exported DMA-BUF file descriptor via [`OwnedFd`] so it is closed automatically on drop.
pub struct DmaBufObject {
    /// Owned DRM PRIME file descriptor for this buffer object.
    pub fd: OwnedFd,
    /// Total byte size of the DRM buffer object.
    pub size: u32,
    /// Vendor-specific DRM format modifier (e.g. tiling/compression layout).
    pub drm_format_modifier: u64,
}

impl std::fmt::Debug for DmaBufObject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DmaBufObject")
            .field("fd", &self.fd.as_raw_fd())
            .field("size", &self.size)
            .field("drm_format_modifier", &self.drm_format_modifier)
            .finish()
    }
}

/// Plane layout inside an exported [`DmaBufLayer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DmaBufPlane {
    /// Index into [`DmaBufExport::objects`] containing this plane's data.
    pub object_index: usize,
    /// Byte offset of this plane within the referenced DRM object.
    pub offset: u32,
    /// Row stride (pitch) in bytes for this plane.
    pub pitch: u32,
}

/// Layer descriptor inside an exported [`DmaBufExport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DmaBufLayer {
    /// DRM fourcc format of this layer (e.g. `DRM_FORMAT_R8`, `DRM_FORMAT_GR88`, `DRM_FORMAT_NV12`).
    pub drm_format: u32,
    /// Plane descriptors belonging to this layer.
    pub planes: Vec<DmaBufPlane>,
}

/// Zero-copy DRM PRIME DMA-BUF representation of a VA-API surface.
#[derive(Debug)]
pub struct DmaBufExport {
    /// Pixel format fourcc of the whole surface (e.g. [`VA_FOURCC_NV12`]).
    pub fourcc: u32,
    /// Surface width in pixels.
    pub width: u32,
    /// Surface height in pixels.
    pub height: u32,
    /// Owned DRM buffer objects backing this surface.
    pub objects: Vec<DmaBufObject>,
    /// Exported plane/layer descriptors referencing [`Self::objects`].
    pub layers: Vec<DmaBufLayer>,
}

impl DmaBufExport {
    /// Returns the raw file descriptor for object `index`, if present.
    pub fn object_raw_fd(&self, index: usize) -> Option<i32> {
        self.objects.get(index).map(|obj| obj.fd.as_raw_fd())
    }
}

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

#[repr(C)]
struct VaCodedBufferSegment {
    size: u32,
    bit_offset: u32,
    status: u32,
    reserved: u32,
    buf: *mut c_void,
    next: *mut VaCodedBufferSegment,
    va_reserved: [u32; VA_PADDING_LOW],
}

const _: () = {
    assert!(std::mem::size_of::<VaCodedBufferSegment>() == 48);
};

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
    fn vaCreateContext(
        dpy: VaDisplay,
        config_id: VaConfigId,
        picture_width: c_int,
        picture_height: c_int,
        flag: c_int,
        render_targets: *mut VaSurfaceId,
        num_render_targets: c_int,
        context: *mut VaContextId,
    ) -> VaStatus;
    fn vaDestroyContext(dpy: VaDisplay, context: VaContextId) -> VaStatus;
    fn vaCreateBuffer(
        dpy: VaDisplay,
        context: VaContextId,
        buf_type: c_int,
        size: c_uint,
        num_elements: c_uint,
        data: *const c_void,
        buf_id: *mut VaBufferId,
    ) -> VaStatus;
    fn vaDestroyBuffer(dpy: VaDisplay, buffer_id: VaBufferId) -> VaStatus;
    fn vaBeginPicture(dpy: VaDisplay, context: VaContextId, render_target: VaSurfaceId)
    -> VaStatus;
    fn vaRenderPicture(
        dpy: VaDisplay,
        context: VaContextId,
        buffers: *mut VaBufferId,
        num_buffers: c_int,
    ) -> VaStatus;
    fn vaEndPicture(dpy: VaDisplay, context: VaContextId) -> VaStatus;
    fn vaSyncSurface(dpy: VaDisplay, render_target: VaSurfaceId) -> VaStatus;
    fn vaDeriveImage(dpy: VaDisplay, surface: VaSurfaceId, image: *mut VaImage) -> VaStatus;
    fn vaDestroyImage(dpy: VaDisplay, image: VaImageId) -> VaStatus;
    fn vaMapBuffer(dpy: VaDisplay, buf_id: VaBufferId, pbuf: *mut *mut c_void) -> VaStatus;
    fn vaUnmapBuffer(dpy: VaDisplay, buf_id: VaBufferId) -> VaStatus;
    fn vaExportSurfaceHandle(
        dpy: VaDisplay,
        surface_id: VaSurfaceId,
        mem_type: u32,
        flags: u32,
        descriptor: *mut c_void,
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
        let _guard = VA_LIFECYCLE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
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
            let _ = unsafe { vaTerminate(display) };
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
        self.create_config_with_attribs(profile, entrypoint, &[])
    }

    /// Creates a RAII [`VaApiConfig`] for `(profile, entrypoint)` with `attribs`.
    pub fn create_config_with_attribs(
        &self,
        profile: VaProfile,
        entrypoint: VaEntrypoint,
        attribs: &[(c_int, c_uint)],
    ) -> Result<VaApiConfig<'_>> {
        let mut config_id: VaConfigId = 0;
        let mut raw_attribs: Vec<VaConfigAttrib> = attribs
            .iter()
            .map(|&(attrib_type, value)| VaConfigAttrib { attrib_type, value })
            .collect();
        let num_attribs = c_int::try_from(raw_attribs.len()).unwrap_or(0);
        let ptr_attribs = if raw_attribs.is_empty() {
            ptr::null_mut()
        } else {
            raw_attribs.as_mut_ptr()
        };
        // SAFETY: `self.display` is valid and `raw_attribs` stays alive for `vaCreateConfig`.
        let status = unsafe {
            vaCreateConfig(
                self.display,
                profile,
                entrypoint,
                ptr_attribs,
                num_attribs,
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

    /// Synchronizes `surface_id` and exports it as a zero-copy DRM PRIME DMA-BUF handle.
    ///
    /// Pass `separate_layers = true` to export one layer per plane (e.g. `R8` + `GR88` for NV12),
    /// or `false` for a single composed layer.
    pub fn export_surface_dmabuf(
        &self,
        surface_id: u32,
        separate_layers: bool,
    ) -> Result<DmaBufExport> {
        // SAFETY: `self.display` is valid and `surface_id` belongs to it.
        // Per `va.h`, `vaSyncSurface` must complete before external API reads.
        let sync_status = unsafe { vaSyncSurface(self.display, surface_id) };
        if sync_status != VA_STATUS_SUCCESS {
            return Err(va_err("vaSyncSurface", sync_status));
        }

        let flags = VA_EXPORT_SURFACE_READ_ONLY
            | if separate_layers {
                VA_EXPORT_SURFACE_SEPARATE_LAYERS
            } else {
                VA_EXPORT_SURFACE_COMPOSED_LAYERS
            };

        let mut desc = VaDrmPrimeSurfaceDescriptor::default();
        for obj in &mut desc.objects {
            obj.fd = -1;
        }

        // SAFETY: `desc` matches libva `VADRMPRIMESurfaceDescriptor` ABI and is writable.
        let status = unsafe {
            vaExportSurfaceHandle(
                self.display,
                surface_id,
                VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2,
                flags,
                (&raw mut desc).cast::<c_void>(),
            )
        };
        if status != VA_STATUS_SUCCESS {
            return Err(va_err("vaExportSurfaceHandle", status));
        }

        // Immediately wrap every valid returned FD in `OwnedFd` so error paths cannot leak FDs.
        let mut owned_fds: Vec<Option<OwnedFd>> = desc
            .objects
            .iter()
            .map(|obj| {
                if obj.fd >= 0 {
                    // SAFETY: `vaExportSurfaceHandle` transfers FD ownership to the caller.
                    Some(unsafe { OwnedFd::from_raw_fd(obj.fd) })
                } else {
                    None
                }
            })
            .collect();

        let num_objects = desc.num_objects as usize;
        let num_layers = desc.num_layers as usize;
        if num_objects == 0 || num_objects > 4 {
            return Err(MediaError::CodecError(format!(
                "vaExportSurfaceHandle returned invalid num_objects={num_objects}"
            )));
        }
        if num_layers == 0 || num_layers > 4 {
            return Err(MediaError::CodecError(format!(
                "vaExportSurfaceHandle returned invalid num_layers={num_layers}"
            )));
        }

        let mut objects = Vec::with_capacity(num_objects);
        for (idx, raw_obj) in desc.objects.iter().take(num_objects).enumerate() {
            let Some(fd) = owned_fds[idx].take() else {
                return Err(MediaError::CodecError(format!(
                    "vaExportSurfaceHandle returned negative fd for object {idx}"
                )));
            };
            objects.push(DmaBufObject {
                fd,
                size: raw_obj.size,
                drm_format_modifier: raw_obj.drm_format_modifier,
            });
        }

        let mut layers = Vec::with_capacity(num_layers);
        for raw_layer in desc.layers.iter().take(num_layers) {
            let num_planes = raw_layer.num_planes as usize;
            if num_planes > 4 {
                return Err(MediaError::CodecError(format!(
                    "vaExportSurfaceHandle returned invalid num_planes={num_planes}"
                )));
            }
            let mut planes = Vec::with_capacity(num_planes);
            for plane_idx in 0..num_planes {
                let object_index = raw_layer.object_index[plane_idx] as usize;
                if object_index >= num_objects {
                    return Err(MediaError::CodecError(format!(
                        "vaExportSurfaceHandle plane object_index={object_index} out of bounds ({num_objects})"
                    )));
                }
                planes.push(DmaBufPlane {
                    object_index,
                    offset: raw_layer.offset[plane_idx],
                    pitch: raw_layer.pitch[plane_idx],
                });
            }
            layers.push(DmaBufLayer {
                drm_format: raw_layer.drm_format,
                planes,
            });
        }

        Ok(DmaBufExport {
            fourcc: desc.fourcc,
            width: desc.width,
            height: desc.height,
            objects,
            layers,
        })
    }
}

impl Drop for VaApiDisplay {
    fn drop(&mut self) {
        if !self.display.is_null() {
            let _guard = VA_LIFECYCLE_LOCK
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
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

/// Safe RAII wrapper around a VA-API `VAContextID` bound to a config and render targets.
pub struct VaApiContext<'a> {
    display: &'a VaApiDisplay,
    context_id: VaContextId,
}

impl<'a> VaApiContext<'a> {
    /// Creates a new VA-API decode/encode context for `config` and `surfaces`.
    pub fn new(
        display: &'a VaApiDisplay,
        config: &VaApiConfig<'a>,
        width: u32,
        height: u32,
        surfaces: &VaApiSurfaces<'a>,
    ) -> Result<Self> {
        let mut target_ids = surfaces.surfaces.clone();
        let mut context_id: VaContextId = 0;
        let w = c_int::try_from(width).unwrap_or(0);
        let h = c_int::try_from(height).unwrap_or(0);
        let n = c_int::try_from(target_ids.len()).unwrap_or(0);
        // SAFETY: `display`, `config`, and `surfaces` are valid and live.
        let status = unsafe {
            vaCreateContext(
                display.display,
                config.config_id,
                w,
                h,
                VA_PROGRESSIVE,
                target_ids.as_mut_ptr(),
                n,
                &raw mut context_id,
            )
        };
        if status != VA_STATUS_SUCCESS {
            return Err(va_err("vaCreateContext", status));
        }
        Ok(Self {
            display,
            context_id,
        })
    }

    /// Returns the raw `VAContextID`.
    pub const fn raw_id(&self) -> u32 {
        self.context_id
    }

    /// Allocates and uploads a VA-API buffer (`buf_type`) initialized from `data`.
    pub fn create_buffer(
        &self,
        buf_type: c_int,
        element_size: usize,
        num_elements: usize,
        data: &[u8],
    ) -> Result<VaApiBuffer<'a>> {
        let mut buf_id: VaBufferId = 0;
        let size_u32 = u32::try_from(element_size).unwrap_or(0);
        let count_u32 = u32::try_from(num_elements).unwrap_or(0);
        let data_ptr = if data.is_empty() {
            ptr::null()
        } else {
            data.as_ptr().cast::<c_void>()
        };
        // SAFETY: `self.display` and `self.context_id` are valid; `data` is readable for upload.
        let status = unsafe {
            vaCreateBuffer(
                self.display.display,
                self.context_id,
                buf_type,
                size_u32,
                count_u32,
                data_ptr,
                &raw mut buf_id,
            )
        };
        if status != VA_STATUS_SUCCESS {
            return Err(va_err("vaCreateBuffer", status));
        }
        Ok(VaApiBuffer {
            display: self.display,
            buffer_id: buf_id,
        })
    }

    /// Creates an empty coded output buffer of `size` bytes for hardware encoding.
    pub fn create_coded_buffer(&self, size: usize) -> Result<VaApiBuffer<'a>> {
        let size_u32 = u32::try_from(size)
            .map_err(|_| MediaError::InvalidData("coded buffer size overflow".to_owned()))?;
        let mut buffer_id: VaBufferId = 0;
        // SAFETY: `data` may be null for `VAEncCodedBufferType`.
        let status = unsafe {
            vaCreateBuffer(
                self.display.display,
                self.context_id,
                VA_BUFFER_ENC_CODED,
                size_u32,
                1,
                ptr::null(),
                &raw mut buffer_id,
            )
        };
        if status != VA_STATUS_SUCCESS {
            return Err(va_err("vaCreateBuffer(coded)", status));
        }
        Ok(VaApiBuffer {
            display: self.display,
            buffer_id,
        })
    }

    /// Maps a `VAEncCodedBufferType` buffer and copies all bitstream segments into a `Vec<u8>`.
    pub fn read_coded_buffer(&self, buf: &VaApiBuffer<'_>) -> Result<Vec<u8>> {
        let mut raw_ptr: *mut c_void = ptr::null_mut();
        // SAFETY: `buf.buffer_id` is a valid coded buffer owned by `self.display`.
        let status = unsafe { vaMapBuffer(self.display.display, buf.buffer_id, &raw mut raw_ptr) };
        if status != VA_STATUS_SUCCESS || raw_ptr.is_null() {
            return Err(va_err("vaMapBuffer(coded)", status));
        }

        let mut out = Vec::new();
        let mut seg_ptr = raw_ptr.cast::<VaCodedBufferSegment>();
        while !seg_ptr.is_null() {
            // SAFETY: `seg_ptr` points to a valid `VACodedBufferSegment` while mapped.
            let seg = unsafe { &*seg_ptr };
            let seg_len = usize::try_from(seg.size).unwrap_or(0);
            if seg_len > 0 && !seg.buf.is_null() {
                // SAFETY: `seg.buf` is valid for `seg.size` bytes while mapped.
                let slice = unsafe { std::slice::from_raw_parts(seg.buf.cast::<u8>(), seg_len) };
                out.extend_from_slice(slice);
            }
            seg_ptr = seg.next;
        }
        // SAFETY: `buf.buffer_id` is currently mapped.
        let _ = unsafe { vaUnmapBuffer(self.display.display, buf.buffer_id) };
        Ok(out)
    }

    /// Begins submitting decode/encode commands targeting `surface_id`.
    pub fn begin_picture(&self, surface_id: u32) -> Result<()> {
        // SAFETY: `self.display` and `self.context_id` are valid.
        let status = unsafe { vaBeginPicture(self.display.display, self.context_id, surface_id) };
        if status != VA_STATUS_SUCCESS {
            return Err(va_err("vaBeginPicture", status));
        }
        Ok(())
    }

    /// Submits a slice of `VABufferID`s for the active picture.
    pub fn render_buffers(&self, buffer_ids: &mut [u32]) -> Result<()> {
        let count = c_int::try_from(buffer_ids.len()).unwrap_or(0);
        // SAFETY: `buffer_ids` points to valid `VABufferID`s.
        let status = unsafe {
            vaRenderPicture(
                self.display.display,
                self.context_id,
                buffer_ids.as_mut_ptr(),
                count,
            )
        };
        if status != VA_STATUS_SUCCESS {
            return Err(va_err("vaRenderPicture", status));
        }
        Ok(())
    }

    /// Finalizes command submission for the active picture.
    pub fn end_picture(&self) -> Result<()> {
        // SAFETY: `self.display` and `self.context_id` are valid.
        let status = unsafe { vaEndPicture(self.display.display, self.context_id) };
        if status != VA_STATUS_SUCCESS {
            return Err(va_err("vaEndPicture", status));
        }
        Ok(())
    }

    /// Blocks until the GPU finishes rendering/decoding `surface_id`.
    pub fn sync_surface(&self, surface_id: u32) -> Result<()> {
        // SAFETY: `self.display` is valid and `surface_id` belongs to it.
        let status = unsafe { vaSyncSurface(self.display.display, surface_id) };
        if status != VA_STATUS_SUCCESS {
            return Err(va_err("vaSyncSurface", status));
        }
        Ok(())
    }

    /// Derives a CPU-mappable [`VaApiImage`] from `surface_id` (`NV12` on Intel/AMD VA-API).
    pub fn derive_image(&self, surface_id: u32) -> Result<VaApiImage<'a>> {
        let mut image = VaImage::default();
        // SAFETY: `image` is a writable `VAImage` matching libva 1.20 ABI.
        let status = unsafe { vaDeriveImage(self.display.display, surface_id, &raw mut image) };
        if status != VA_STATUS_SUCCESS {
            return Err(va_err("vaDeriveImage", status));
        }
        Ok(VaApiImage {
            display: self.display,
            image,
        })
    }

    /// Synchronizes `surface_id` and exports it as a zero-copy DRM PRIME DMA-BUF handle.
    pub fn export_surface_dmabuf(
        &self,
        surface_id: u32,
        separate_layers: bool,
    ) -> Result<DmaBufExport> {
        self.display
            .export_surface_dmabuf(surface_id, separate_layers)
    }
}

impl Drop for VaApiContext<'_> {
    fn drop(&mut self) {
        // SAFETY: `self.display` outlives `self` and `context_id` is valid.
        let _ = unsafe { vaDestroyContext(self.display.display, self.context_id) };
    }
}

/// Safe RAII wrapper around a VA-API `VABufferID`.
pub struct VaApiBuffer<'a> {
    display: &'a VaApiDisplay,
    buffer_id: VaBufferId,
}

impl VaApiBuffer<'_> {
    /// Returns the raw `VABufferID`.
    pub const fn raw_id(&self) -> u32 {
        self.buffer_id
    }
}

impl Drop for VaApiBuffer<'_> {
    fn drop(&mut self) {
        // SAFETY: `self.display` outlives `self` and `buffer_id` is valid.
        let _ = unsafe { vaDestroyBuffer(self.display.display, self.buffer_id) };
    }
}

/// Safe RAII wrapper around a derived `VAImage` for GPU-to-CPU frame readout.
pub struct VaApiImage<'a> {
    display: &'a VaApiDisplay,
    image: VaImage,
}

impl VaApiImage<'_> {
    /// Returns the image dimensions `(width, height)`.
    pub const fn dimensions(&self) -> (u32, u32) {
        (self.image.width as u32, self.image.height as u32)
    }

    /// Returns the fourcc pixel format identifier (e.g. [`VA_FOURCC_NV12`]).
    pub const fn fourcc(&self) -> u32 {
        self.image.format.fourcc
    }

    /// Maps the underlying GPU image buffer and copies an `NV12` frame into a planar
    /// [`PixelFormat::Yuv420p`] [`VideoFrame`].
    #[allow(clippy::similar_names)]
    pub fn read_yuv420p(&self, time_base: TimeBase) -> Result<VideoFrame> {
        if self.image.format.fourcc != VA_FOURCC_NV12 {
            return Err(MediaError::UnsupportedFormat(format!(
                "unsupported VAImage fourcc: 0x{:08x}",
                self.image.format.fourcc
            )));
        }
        let width = u32::from(self.image.width);
        let height = u32::from(self.image.height);
        let mut raw_ptr: *mut c_void = ptr::null_mut();
        // SAFETY: `self.display` and `self.image.buf` are valid.
        let status = unsafe { vaMapBuffer(self.display.display, self.image.buf, &raw mut raw_ptr) };
        if status != VA_STATUS_SUCCESS || raw_ptr.is_null() {
            return Err(va_err("vaMapBuffer", status));
        }

        let res = (|| -> Result<VideoFrame> {
            let total_len = usize::try_from(self.image.data_size)
                .map_err(|_| MediaError::InvalidData("VAImage data_size overflow".to_owned()))?;
            // SAFETY: `raw_ptr` is mapped for `self.image.data_size` readable bytes until `vaUnmapBuffer`.
            let src = unsafe { std::slice::from_raw_parts(raw_ptr.cast::<u8>(), total_len) };

            let mut vf = VideoFrame::allocate(
                width,
                height,
                PixelFormat::Yuv420p,
                FrameInfo::new(time_base),
            )?;
            let w = width as usize;
            let h = height as usize;
            let cw = w.div_ceil(2);
            let ch = h.div_ceil(2);
            let y_pitch = self.image.pitches[0] as usize;
            let uv_pitch = self.image.pitches[1] as usize;
            let y_off = self.image.offsets[0] as usize;
            let uv_off = self.image.offsets[1] as usize;

            let planes = vf.buffer.planes_mut();
            let (y_slice, uv_slices) = planes.split_at_mut(1);
            let (u_slice, v_slice) = uv_slices.split_at_mut(1);
            let dst_y_stride = y_slice[0].stride();
            let dst_u_stride = u_slice[0].stride();
            let dst_v_stride = v_slice[0].stride();

            for row in 0..h {
                let s_start = y_off + row * y_pitch;
                let d_start = row * dst_y_stride;
                let src_row = src
                    .get(s_start..s_start + w)
                    .ok_or_else(|| MediaError::InvalidData("VAImage Y plane OOB".to_owned()))?;
                y_slice[0].data_mut()[d_start..d_start + w].copy_from_slice(src_row);
            }

            for row in 0..ch {
                let s_start = uv_off + row * uv_pitch;
                let du_start = row * dst_u_stride;
                let dv_start = row * dst_v_stride;
                let src_row = src
                    .get(s_start..s_start + cw * 2)
                    .ok_or_else(|| MediaError::InvalidData("VAImage UV plane OOB".to_owned()))?;
                let u_data = u_slice[0].data_mut();
                let v_data = v_slice[0].data_mut();
                for col in 0..cw {
                    u_data[du_start + col] = src_row[col * 2];
                    v_data[dv_start + col] = src_row[col * 2 + 1];
                }
            }

            Ok(vf)
        })();

        // SAFETY: Matches the successful `vaMapBuffer` above.
        let _ = unsafe { vaUnmapBuffer(self.display.display, self.image.buf) };
        res
    }

    /// Maps the underlying `NV12` GPU image buffer and uploads a [`PixelFormat::Yuv420p`]
    /// [`VideoFrame`] into it.
    #[allow(clippy::similar_names)]
    pub fn write_yuv420p(&self, frame: &VideoFrame) -> Result<()> {
        if frame.format != PixelFormat::Yuv420p {
            return Err(MediaError::UnsupportedFormat(format!(
                "write_yuv420p expects Yuv420p, got {:?}",
                frame.format
            )));
        }
        if self.image.format.fourcc != VA_FOURCC_NV12 {
            return Err(MediaError::UnsupportedFormat(format!(
                "unsupported VAImage fourcc for upload: 0x{:08x}",
                self.image.format.fourcc
            )));
        }
        let img_w = usize::from(self.image.width);
        let img_h = usize::from(self.image.height);
        let copy_w = (frame.width as usize).min(img_w);
        let copy_h = (frame.height as usize).min(img_h);
        let copy_cw = copy_w.div_ceil(2);
        let copy_ch = copy_h.div_ceil(2);

        let y_src = frame
            .buffer
            .plane(0)
            .ok_or_else(|| MediaError::InvalidData("missing Y plane".to_owned()))?;
        let u_src = frame
            .buffer
            .plane(1)
            .ok_or_else(|| MediaError::InvalidData("missing U plane".to_owned()))?;
        let v_src = frame
            .buffer
            .plane(2)
            .ok_or_else(|| MediaError::InvalidData("missing V plane".to_owned()))?;

        let mut raw_ptr: *mut c_void = ptr::null_mut();
        // SAFETY: `self.display` and `self.image.buf` are valid.
        let status = unsafe { vaMapBuffer(self.display.display, self.image.buf, &raw mut raw_ptr) };
        if status != VA_STATUS_SUCCESS || raw_ptr.is_null() {
            return Err(va_err("vaMapBuffer(upload)", status));
        }

        let res = (|| -> Result<()> {
            let total_len = usize::try_from(self.image.data_size)
                .map_err(|_| MediaError::InvalidData("VAImage data_size overflow".to_owned()))?;
            // SAFETY: `raw_ptr` is mapped for `total_len` writable bytes until `vaUnmapBuffer`.
            let dst = unsafe { std::slice::from_raw_parts_mut(raw_ptr.cast::<u8>(), total_len) };

            let y_pitch = usize::try_from(self.image.pitches[0]).unwrap_or(0);
            let y_off = usize::try_from(self.image.offsets[0]).unwrap_or(0);
            let uv_pitch = usize::try_from(self.image.pitches[1]).unwrap_or(0);
            let uv_off = usize::try_from(self.image.offsets[1]).unwrap_or(0);

            for row in 0..copy_h {
                let s0 = row * y_src.stride();
                let d0 = y_off + row * y_pitch;
                if s0 + copy_w <= y_src.data().len() && d0 + copy_w <= dst.len() {
                    dst[d0..d0 + copy_w].copy_from_slice(&y_src.data()[s0..s0 + copy_w]);
                }
            }
            for row in 0..copy_ch {
                let us0 = row * u_src.stride();
                let vs0 = row * v_src.stride();
                let d0 = uv_off + row * uv_pitch;
                if us0 + copy_cw <= u_src.data().len()
                    && vs0 + copy_cw <= v_src.data().len()
                    && d0 + copy_cw * 2 <= dst.len()
                {
                    let u_row = &u_src.data()[us0..us0 + copy_cw];
                    let v_row = &v_src.data()[vs0..vs0 + copy_cw];
                    let d_row = &mut dst[d0..d0 + copy_cw * 2];
                    for col in 0..copy_cw {
                        d_row[col * 2] = u_row[col];
                        d_row[col * 2 + 1] = v_row[col];
                    }
                }
            }
            Ok(())
        })();

        // SAFETY: Matches the successful `vaMapBuffer` above.
        let _ = unsafe { vaUnmapBuffer(self.display.display, self.image.buf) };
        res
    }
}

impl Drop for VaApiImage<'_> {
    fn drop(&mut self) {
        // SAFETY: `self.display` outlives `self` and `image_id` is valid.
        let _ = unsafe { vaDestroyImage(self.display.display, self.image.image_id) };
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

        let ctx = VaApiContext::new(&dpy, &cfg, 128, 128, &surfaces).expect("create context");
        assert_ne!(ctx.raw_id(), VA_INVALID_ID);
        let sid = surfaces.ids()[0];
        ctx.sync_surface(sid).expect("sync_surface");

        let img = ctx.derive_image(sid).expect("derive_image");
        assert_eq!(img.dimensions(), (128, 128));
        assert_eq!(img.fourcc(), VA_FOURCC_NV12);
        let tb = TimeBase::new(1, 30).expect("tb");
        let vf = img.read_yuv420p(tb).expect("read_yuv420p");
        assert_eq!(vf.format, PixelFormat::Yuv420p);
        assert_eq!((vf.width, vf.height), (128, 128));
    }

    #[test]
    fn vaapi_export_surface_dmabuf_separate_and_composed_layers() {
        let Ok(dpy) = VaApiDisplay::open_default() else {
            // Skip gracefully on headless runners without accessible DRM render nodes.
            return;
        };
        let surfaces = dpy.create_surfaces(320, 240, 1).expect("create surface");
        let sid = surfaces.ids()[0];

        let sep = dpy
            .export_surface_dmabuf(sid, true)
            .expect("export separate layers");
        assert_eq!(sep.width, 320);
        assert_eq!(sep.height, 240);
        assert!(!sep.objects.is_empty());
        assert!(sep.object_raw_fd(0).is_some_and(|fd| fd >= 0));
        assert!(sep.objects[0].size > 0);
        assert_eq!(sep.layers.len(), 2, "expected R8 + GR88 separate layers");
        for layer in &sep.layers {
            assert_ne!(layer.planes.len(), 0);
            assert!(layer.planes[0].pitch > 0);
        }

        let comp = dpy
            .export_surface_dmabuf(sid, false)
            .expect("export composed layer");
        assert_eq!(comp.layers.len(), 1, "expected single composed NV12 layer");
        assert!(comp.layers[0].planes.len() >= 2);
        assert!(comp.object_raw_fd(0).is_some_and(|fd| fd >= 0));
    }
}
