//! H.264 Decoded Picture Buffer (DPB) for reference frame management
//! (ITU-T H.264 §8.2.5).

use std::collections::VecDeque;

use media_video::VideoFrame;

/// A decoded reference frame stored in the [`DecodedPictureBuffer`].
#[derive(Debug, Clone)]
pub struct ReferenceFrame {
    /// Reconstructed `Yuv420p` frame.
    pub frame: VideoFrame,
    /// `frame_num` from the slice header.
    pub frame_num: u32,
    /// Picture Order Count.
    pub poc: i32,
}

/// Sliding-window Decoded Picture Buffer (DPB) holding up to `max_ref_frames`
/// short-term reference pictures in most-recent-first order.
#[derive(Debug)]
pub struct DecodedPictureBuffer {
    max_ref_frames: usize,
    refs: VecDeque<ReferenceFrame>,
}

impl DecodedPictureBuffer {
    /// Creates a DPB with capacity `max_ref_frames.max(1)`.
    pub fn new(max_ref_frames: usize) -> Self {
        let cap = max_ref_frames.max(1);
        Self {
            max_ref_frames: cap,
            refs: VecDeque::with_capacity(cap),
        }
    }

    /// Updates the maximum reference frame capacity (e.g., when a new SPS is activated).
    pub fn set_max_ref_frames(&mut self, max_ref_frames: usize) {
        self.max_ref_frames = max_ref_frames.max(1);
        while self.refs.len() > self.max_ref_frames {
            self.refs.pop_back();
        }
    }

    /// Clears all reference pictures (e.g., on IDR picture or `Decoder::reset`).
    pub fn clear(&mut self) {
        self.refs.clear();
    }

    /// Inserts a newly decoded reference picture at index 0 (most recent),
    /// evicting the oldest reference if full (sliding window).
    pub fn push_reference(&mut self, frame: VideoFrame, frame_num: u32, poc: i32) {
        if self.refs.len() >= self.max_ref_frames {
            self.refs.pop_back();
        }
        self.refs.push_front(ReferenceFrame {
            frame,
            frame_num,
            poc,
        });
    }

    /// Returns the L0 reference picture at `ref_idx` (`0` = most recent).
    pub fn get_ref_l0(&self, ref_idx: usize) -> Option<&ReferenceFrame> {
        self.refs.get(ref_idx)
    }

    /// Returns the number of reference pictures currently held in the DPB.
    pub fn len(&self) -> usize {
        self.refs.len()
    }

    /// Returns `true` if the DPB is empty.
    pub fn is_empty(&self) -> bool {
        self.refs.is_empty()
    }
}
