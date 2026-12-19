//! Pure-Rust AV1 video [`Decoder`] backed by `rav1d`.

#![allow(unsafe_code)]

use std::collections::VecDeque;
use std::mem::MaybeUninit;
use std::ptr::NonNull;

use media_core::{CodecId, CodecParameters, FrameInfo, MediaError, Packet, Result, TimeBase};
use media_video::{PixelFormat, VideoFrame};
use rav1d::include::dav1d::data::Dav1dData;
use rav1d::include::dav1d::dav1d::{Dav1dContext, Dav1dSettings};
use rav1d::include::dav1d::headers::{
    DAV1D_PIXEL_LAYOUT_I400, DAV1D_PIXEL_LAYOUT_I420, DAV1D_PIXEL_LAYOUT_I422,
    DAV1D_PIXEL_LAYOUT_I444,
};
use rav1d::include::dav1d::picture::Dav1dPicture;
use rav1d::src::lib::{
    dav1d_close, dav1d_data_create, dav1d_data_unref, dav1d_default_settings, dav1d_flush,
    dav1d_get_picture, dav1d_open, dav1d_picture_unref, dav1d_send_data,
};

use crate::decoder::{DecodedFrame, Decoder};

const fn is_eagain(code: i32) -> bool {
    // EAGAIN is 11 on Linux/Windows and 35 on macOS/BSD.
    code == -11 || code == -35
}

/// Pure-Rust AV1 video decoder powered by `rav1d` (pure-Rust port of `dav1d`).
pub struct Av1Decoder {
    ctx: Option<Dav1dContext>,
    time_base: TimeBase,
    pending: VecDeque<VideoFrame>,
    flushed: bool,
}

// SAFETY: `Dav1dContext` is an internal `Arc<Rav1dContext>` designed for cross-thread ownership.
unsafe impl Send for Av1Decoder {}

impl Av1Decoder {
    /// Creates a new AV1 decoder from container [`CodecParameters`].
    pub fn new(params: &CodecParameters) -> Result<Self> {
        if params.codec_id != CodecId::Av1 {
            return Err(MediaError::UnsupportedCodec(params.codec_id.clone()));
        }

        let mut settings = MaybeUninit::<Dav1dSettings>::uninit();
        let mut ctx: Option<Dav1dContext> = None;

        // SAFETY: `settings` and `ctx` are valid stack pointers; `rav1d` initializes both.
        let rc = unsafe {
            dav1d_default_settings(NonNull::new_unchecked(settings.as_mut_ptr()));
            let mut settings = settings.assume_init();
            // `0` lets rav1d auto-detect available CPU cores for parallel tile/frame decoding,
            // while `max_frame_delay = 1` keeps frame-accurate seeking latency low.
            settings.n_threads = 0;
            settings.max_frame_delay = 1;
            dav1d_open(
                Some(NonNull::from(&mut ctx)),
                Some(NonNull::from(&mut settings)),
            )
        };
        if rc.0 != 0 || ctx.is_none() {
            return Err(MediaError::CodecError(format!(
                "rav1d dav1d_open failed with code {}",
                rc.0
            )));
        }

        let time_base = params
            .video
            .as_ref()
            .and_then(|v| v.frame_rate)
            .and_then(|r| TimeBase::new(r.den, r.num).ok())
            .unwrap_or_else(|| TimeBase::new(1, 90_000).unwrap());

        Ok(Self {
            ctx,
            time_base,
            pending: VecDeque::new(),
            flushed: false,
        })
    }

    fn drain_pictures(&mut self, pkt_time_base: TimeBase) -> Result<()> {
        let Some(ctx) = self.ctx else {
            return Err(MediaError::CodecError("AV1 context closed".to_owned()));
        };

        loop {
            let mut pic = Dav1dPicture::default();
            // SAFETY: `ctx` is an open `Dav1dContext` and `pic` is a valid out-parameter.
            let rc = unsafe { dav1d_get_picture(Some(ctx), Some(NonNull::from(&mut pic))) };
            if is_eagain(rc.0) {
                return Ok(());
            }
            if rc.0 != 0 {
                return Err(MediaError::InvalidData(format!(
                    "AV1 decode error ({})",
                    rc.0
                )));
            }

            let converted = dav1d_picture_to_video_frame(&pic, pkt_time_base);
            // SAFETY: `pic` was populated by `dav1d_get_picture` and must be unreffed.
            unsafe {
                dav1d_picture_unref(Some(NonNull::from(&mut pic)));
            }
            self.pending.push_back(converted?);
        }
    }
}

impl Drop for Av1Decoder {
    fn drop(&mut self) {
        if self.ctx.is_some() {
            // SAFETY: `self.ctx` was created by `dav1d_open` and is closed once here.
            unsafe {
                dav1d_close(Some(NonNull::from(&mut self.ctx)));
            }
        }
    }
}

impl Decoder for Av1Decoder {
    fn codec_id(&self) -> CodecId {
        CodecId::Av1
    }

    fn send_packet(&mut self, packet: &Packet) -> Result<()> {
        if self.flushed {
            return Err(MediaError::EndOfStream);
        }
        if packet.data.is_empty() {
            return Ok(());
        }
        let Some(ctx) = self.ctx else {
            return Err(MediaError::CodecError("AV1 context closed".to_owned()));
        };
        self.time_base = packet.time_base;

        let mut data = Dav1dData::default();
        // SAFETY: `data` is a valid stack struct; `dav1d_data_create` allocates `len` bytes.
        let dst_ptr =
            unsafe { dav1d_data_create(Some(NonNull::from(&mut data)), packet.data.len()) };
        if dst_ptr.is_null() {
            return Err(MediaError::CodecError(
                "rav1d dav1d_data_create allocation failed".to_owned(),
            ));
        }
        // SAFETY: `dst_ptr` points to a newly allocated buffer of `packet.data.len()` bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(packet.data.as_ptr(), dst_ptr, packet.data.len());
        }
        data.m.timestamp = packet.pts.unwrap_or(0);
        data.m.duration = packet.duration.unwrap_or(0);

        loop {
            // SAFETY: `ctx` is valid and `data` holds the AV1 OBU payload.
            let rc = unsafe { dav1d_send_data(Some(ctx), Some(NonNull::from(&mut data))) };
            if rc.0 == 0 {
                break;
            }
            if is_eagain(rc.0) {
                self.drain_pictures(packet.time_base)?;
                continue;
            }
            // SAFETY: clean up unconsumed `data` on error.
            unsafe {
                dav1d_data_unref(Some(NonNull::from(&mut data)));
            }
            return Err(MediaError::InvalidData(format!(
                "AV1 send_data failed ({})",
                rc.0
            )));
        }

        self.drain_pictures(packet.time_base)
    }

    fn receive_frame(&mut self) -> Result<DecodedFrame> {
        if let Some(frame) = self.pending.pop_front() {
            Ok(DecodedFrame::Video(frame))
        } else if self.flushed {
            Err(MediaError::EndOfStream)
        } else {
            Err(MediaError::NeedMoreData)
        }
    }

    fn flush(&mut self) -> Result<()> {
        self.flushed = true;
        self.drain_pictures(self.time_base)
    }

    fn reset(&mut self) {
        if let Some(ctx) = self.ctx {
            // SAFETY: `ctx` is an open `Dav1dContext`.
            unsafe {
                dav1d_flush(ctx);
            }
        }
        self.pending.clear();
        self.flushed = false;
    }
}

fn dav1d_picture_to_video_frame(pic: &Dav1dPicture, time_base: TimeBase) -> Result<VideoFrame> {
    let w = u32::try_from(pic.p.w)
        .map_err(|_| MediaError::InvalidData("invalid AV1 frame width".to_owned()))?;
    let h = u32::try_from(pic.p.h)
        .map_err(|_| MediaError::InvalidData("invalid AV1 frame height".to_owned()))?;
    if w == 0 || h == 0 {
        return Err(MediaError::InvalidData(
            "zero AV1 frame dimensions".to_owned(),
        ));
    }
    let shift = match pic.p.bpc {
        8 => 0_u32,
        10 => 2_u32,
        12 => 4_u32,
        other => {
            return Err(MediaError::UnsupportedFormat(format!(
                "unsupported AV1 bit depth {other}"
            )));
        }
    };

    let mut info = FrameInfo::new(time_base);
    info.pts = Some(pic.m.timestamp);
    info.duration = (pic.m.duration > 0).then_some(pic.m.duration);
    let mut vf = VideoFrame::allocate(w, h, PixelFormat::Yuv420p, info)?;

    let y_src = pic.data[0]
        .ok_or_else(|| MediaError::InvalidData("AV1 picture missing Y plane".to_owned()))?
        .as_ptr()
        .cast::<u8>();
    let y_stride = pic.stride[0].unsigned_abs();
    let w_us = w as usize;
    let h_us = h as usize;
    copy_av1_plane(
        y_src,
        y_stride,
        &mut vf.buffer.planes_mut()[0],
        w_us,
        h_us,
        1,
        1,
        shift,
    );

    if pic.p.layout == DAV1D_PIXEL_LAYOUT_I400 {
        vf.buffer.planes_mut()[1].data_mut().fill(128);
        vf.buffer.planes_mut()[2].data_mut().fill(128);
        return Ok(vf);
    }

    let uv_stride = pic.stride[1].unsigned_abs();
    let (h_step, v_step) = match pic.p.layout {
        DAV1D_PIXEL_LAYOUT_I420 => (1_usize, 1_usize),
        DAV1D_PIXEL_LAYOUT_I422 => (1_usize, 2_usize),
        DAV1D_PIXEL_LAYOUT_I444 => (2_usize, 2_usize),
        other => {
            return Err(MediaError::UnsupportedFormat(format!(
                "unsupported AV1 pixel layout {other}"
            )));
        }
    };

    let cw = w_us.div_ceil(2);
    let ch = h_us.div_ceil(2);
    for plane_idx in [1_usize, 2_usize] {
        let src_ptr = pic.data[plane_idx]
            .ok_or_else(|| MediaError::InvalidData("AV1 picture missing chroma plane".to_owned()))?
            .as_ptr()
            .cast::<u8>();
        copy_av1_plane(
            src_ptr,
            uv_stride,
            &mut vf.buffer.planes_mut()[plane_idx],
            cw,
            ch,
            h_step,
            v_step,
            shift,
        );
    }

    Ok(vf)
}

#[allow(clippy::too_many_arguments)]
fn copy_av1_plane(
    src_ptr: *const u8,
    src_stride: usize,
    dst_plane: &mut media_video::Plane,
    width: usize,
    height: usize,
    h_step: usize,
    v_step: usize,
    shift: u32,
) {
    let dst_stride = dst_plane.stride();
    let dst_data = dst_plane.data_mut();
    let bytes_per_sample = if shift == 0 { 1 } else { 2 };

    for row in 0..height {
        let src_y = row * v_step;
        let dst_row = &mut dst_data[row * dst_stride..row * dst_stride + width];
        // SAFETY: `src_ptr` points to a valid `rav1d` plane buffer for this row.
        let src_bytes = unsafe {
            std::slice::from_raw_parts(
                src_ptr.add(src_y * src_stride),
                width * h_step * bytes_per_sample,
            )
        };
        if shift == 0 {
            if h_step == 1 {
                dst_row.copy_from_slice(src_bytes);
            } else {
                for (col, d) in dst_row.iter_mut().enumerate() {
                    *d = src_bytes[col * h_step];
                }
            }
        } else {
            for (col, d) in dst_row.iter_mut().enumerate() {
                let off = col * h_step * 2;
                let s =
                    u32::from(u16::from_ne_bytes([src_bytes[off], src_bytes[off + 1]])) >> shift;
                *d = u8::try_from(s.min(255)).unwrap_or(255);
            }
        }
    }
}
