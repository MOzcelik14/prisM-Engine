//! H.264 Decoded Picture Buffer (DPB) for reference frame management
//! and L0/L1 reference list construction (ITU-T H.264 §8.2.4, §8.2.5).

use std::collections::VecDeque;

use media_video::VideoFrame;

use crate::h264::slice::{SliceHeader, SliceType};

/// A decoded reference frame stored in the [`DecodedPictureBuffer`].
#[derive(Debug, Clone)]
pub struct ReferenceFrame {
    /// Reconstructed `Yuv420p` frame.
    pub frame: VideoFrame,
    /// `frame_num` from the slice header.
    pub frame_num: u32,
    /// Picture Order Count.
    pub poc: i32,
    /// Per-MB 4x4 grid marking blocks where `ref_l0 == 0` and `|mv_l0| <= 1` quarter-pel (`colZeroFlag`).
    pub col_zero: Vec<[bool; 16]>,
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

    /// Drains all reference frames so the caller can recycle their pixel buffers.
    pub fn drain_frames(&mut self) -> impl Iterator<Item = VideoFrame> + '_ {
        self.refs.drain(..).map(|r| r.frame)
    }

    /// Inserts a newly decoded reference picture at index 0 (most recent),
    /// evicting the oldest reference if full (sliding window).
    pub fn push_reference(&mut self, frame: VideoFrame, frame_num: u32, poc: i32) {
        self.push_reference_with_col(frame, frame_num, poc, Vec::new());
    }

    /// Inserts a newly decoded reference picture with its `colZeroFlag` 4x4 grid.
    pub fn push_reference_with_col(
        &mut self,
        frame: VideoFrame,
        frame_num: u32,
        poc: i32,
        col_zero: Vec<[bool; 16]>,
    ) {
        let _ = self.push_reference_with_col_evict(frame, frame_num, poc, col_zero);
    }

    /// Applies `dec_ref_pic_marking()` MMCO commands and returns any removed frames for pooling.
    pub fn apply_mmco(
        &mut self,
        ops: &[crate::h264::slice::MmcoOp],
        cur_frame_num: u32,
        max_frame_num: u32,
    ) -> Vec<VideoFrame> {
        use crate::h264::slice::MmcoOp;
        let mut evicted = Vec::new();
        let mod_fn = max_frame_num.max(1);
        for &op in ops {
            match op {
                MmcoOp::MarkShortTermUnused {
                    difference_of_pic_nums_minus1,
                } => {
                    let sub = (difference_of_pic_nums_minus1 + 1) % mod_fn;
                    let pic_num_x = if cur_frame_num >= sub {
                        cur_frame_num - sub
                    } else {
                        cur_frame_num + mod_fn - sub
                    };
                    if let Some(pos) = self.refs.iter().position(|r| r.frame_num == pic_num_x)
                        && let Some(removed) = self.refs.remove(pos)
                    {
                        evicted.push(removed.frame);
                    }
                }
                MmcoOp::ResetAll => {
                    evicted.extend(self.refs.drain(..).map(|r| r.frame));
                }
                MmcoOp::Other(_) => {}
            }
        }
        evicted
    }

    /// Inserts a newly decoded reference picture, returning any evicted oldest frame
    /// for buffer pooling.
    pub fn push_reference_with_col_evict(
        &mut self,
        frame: VideoFrame,
        frame_num: u32,
        poc: i32,
        col_zero: Vec<[bool; 16]>,
    ) -> Option<VideoFrame> {
        let evicted = if self.refs.len() >= self.max_ref_frames {
            self.refs.pop_back().map(|r| r.frame)
        } else {
            None
        };
        self.refs.push_front(ReferenceFrame {
            frame,
            frame_num,
            poc,
            col_zero,
        });
        evicted
    }

    /// Returns the raw DPB reference at `ref_idx` (`0` = most recently decoded).
    pub fn get_ref_l0(&self, ref_idx: usize) -> Option<&ReferenceFrame> {
        self.refs.get(ref_idx)
    }

    /// Builds ordered L0 and L1 reference lists for `slice` per ITU-T H.264 §8.2.4,
    /// including `ref_pic_list_modification()`.
    pub fn build_ref_lists(
        &self,
        slice: &SliceHeader,
        cur_poc: i32,
        max_frame_num: u32,
    ) -> (Vec<ReferenceFrame>, Vec<ReferenceFrame>) {
        let pool: Vec<ReferenceFrame> = self.refs.iter().cloned().collect();
        if pool.is_empty() {
            return (Vec::new(), Vec::new());
        }

        let active_l0 = usize::try_from(slice.num_ref_idx_l0_active_minus1).unwrap_or(0) + 1;
        let active_l1 = usize::try_from(slice.num_ref_idx_l1_active_minus1).unwrap_or(0) + 1;

        if slice.slice_type != SliceType::B {
            let mut l0 = pool.clone();
            let max_fn_i64 = i64::from(max_frame_num);
            l0.sort_by_key(|r| {
                let wrap = if r.frame_num > slice.frame_num {
                    i64::from(r.frame_num) - max_fn_i64
                } else {
                    i64::from(r.frame_num)
                };
                std::cmp::Reverse(wrap)
            });
            apply_ref_mod(
                &mut l0,
                &pool,
                &slice.ref_pic_list_mod_l0,
                slice.frame_num,
                max_frame_num,
                active_l0,
            );
            return (l0, Vec::new());
        }

        // B-slice L0: POC < cur_poc descending, then POC > cur_poc ascending (§8.2.4.2.3).
        let mut l0_past: Vec<ReferenceFrame> =
            pool.iter().filter(|r| r.poc < cur_poc).cloned().collect();
        l0_past.sort_by_key(|a| std::cmp::Reverse(a.poc));
        let mut l0_future: Vec<ReferenceFrame> =
            pool.iter().filter(|r| r.poc >= cur_poc).cloned().collect();
        l0_future.sort_by_key(|r| r.poc);
        let mut l0 = l0_past;
        l0.extend(l0_future);

        // B-slice L1: POC > cur_poc ascending, then POC < cur_poc descending.
        let mut l1_future: Vec<ReferenceFrame> =
            pool.iter().filter(|r| r.poc > cur_poc).cloned().collect();
        l1_future.sort_by_key(|r| r.poc);
        let mut l1_past: Vec<ReferenceFrame> =
            pool.iter().filter(|r| r.poc <= cur_poc).cloned().collect();
        l1_past.sort_by_key(|a| std::cmp::Reverse(a.poc));
        let mut l1 = l1_future;
        l1.extend(l1_past);

        if l1.len() > 1
            && l0.len() == l1.len()
            && l0
                .iter()
                .zip(l1.iter())
                .all(|(a, b)| a.poc == b.poc && a.frame_num == b.frame_num)
        {
            l1.swap(0, 1);
        }

        apply_ref_mod(
            &mut l0,
            &pool,
            &slice.ref_pic_list_mod_l0,
            slice.frame_num,
            max_frame_num,
            active_l0,
        );
        apply_ref_mod(
            &mut l1,
            &pool,
            &slice.ref_pic_list_mod_l1,
            slice.frame_num,
            max_frame_num,
            active_l1,
        );
        (l0, l1)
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

fn apply_ref_mod(
    list: &mut Vec<ReferenceFrame>,
    pool: &[ReferenceFrame],
    mods: &[(u32, u32)],
    cur_frame_num: u32,
    max_frame_num: u32,
    active_len: usize,
) {
    let mut pic_num_pred = cur_frame_num;
    let mod_fn = max_frame_num.max(1);
    let mut ref_idx = 0_usize;

    for &(idc, val) in mods {
        if idc > 1 {
            continue;
        }
        let abs_diff = val + 1;
        let pic_num = if idc == 0 {
            let sub = abs_diff % mod_fn;
            if pic_num_pred >= sub {
                pic_num_pred - sub
            } else {
                pic_num_pred + mod_fn - sub
            }
        } else {
            (pic_num_pred + abs_diff) % mod_fn
        };
        pic_num_pred = pic_num;

        if let Some(cand) = pool.iter().find(|r| r.frame_num == pic_num).cloned() {
            list.insert(ref_idx, cand);
            ref_idx += 1;
            let mut k = ref_idx;
            while k < list.len() {
                if list[k].frame_num == pic_num {
                    list.remove(k);
                } else {
                    k += 1;
                }
            }
        }
    }

    if list.len() > active_len {
        list.truncate(active_len);
    }
}
