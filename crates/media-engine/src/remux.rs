//! High-level lossless remuxing and keyframe-aligned range cutting helpers.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufWriter, Seek, Write};
use std::path::Path;

use media_container::{
    Demuxer, MkvMuxer, Mp4Muxer, Muxer, OggMuxer, SeekMode, WavMuxer, WebmMuxer, open_demuxer,
};
use media_core::{MediaError, MediaType, Result, StreamId, TimeBase, Timestamp};
use media_io::FileSource;

use crate::cancel::CancellationToken;
use crate::export::ExportContainer;

/// Summary counters returned by remuxing helpers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemuxStats {
    /// Number of elementary streams registered in the output container.
    pub streams: usize,
    /// Total number of compressed packets copied into the output container.
    pub packets: u64,
    /// Total payload bytes written into the output container.
    pub bytes: u64,
}

/// Output container formats supported by lossless remuxing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RemuxContainer {
    /// ISO BMFF MP4 container (`.mp4`).
    Mp4,
    /// Matroska container (`.mkv`).
    Mkv,
    /// `WebM` container (`.webm`).
    Webm,
    /// Ogg container (`.ogg` / `.opus`).
    Ogg,
    /// RIFF/WAVE PCM container (`.wav`).
    Wav,
}

impl From<ExportContainer> for RemuxContainer {
    fn from(value: ExportContainer) -> Self {
        match value {
            ExportContainer::Mp4 => Self::Mp4,
            ExportContainer::Mkv => Self::Mkv,
            ExportContainer::Webm => Self::Webm,
        }
    }
}

/// Configuration for [`remux_with_options`] and [`remux_path_with_options`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemuxOptions {
    /// Target output container format.
    pub container: RemuxContainer,
    /// Write MP4 `moov` atom before `mdat` for fast-start streaming (MP4 only).
    pub faststart: bool,
    /// Optional inclusive start timestamp in microseconds (snaps to preceding keyframe).
    pub start_us: Option<i64>,
    /// Optional exclusive end timestamp in microseconds.
    pub end_us: Option<i64>,
}

impl RemuxOptions {
    /// Creates default full-file remux options for `container`.
    pub const fn new(container: RemuxContainer) -> Self {
        Self {
            container,
            faststart: false,
            start_us: None,
            end_us: None,
        }
    }

    /// Enables MP4 fast-start (`moov` before `mdat`).
    #[must_use]
    pub const fn with_faststart(mut self, faststart: bool) -> Self {
        self.faststart = faststart;
        self
    }

    /// Restricts remuxing to `[start_us, end_us]` (keyframe-aligned at the start).
    #[must_use]
    pub const fn with_range_us(mut self, start_us: Option<i64>, end_us: Option<i64>) -> Self {
        self.start_us = start_us;
        self.end_us = end_us;
        self
    }
}

/// Losslessly remuxes all supported packets from `demuxer` into an MP4 container written to `writer`.
pub fn remux_to_mp4<D: Demuxer, W: Write + Seek + Send>(
    demuxer: &mut D,
    writer: W,
) -> Result<RemuxStats> {
    let mut muxer = Mp4Muxer::new(writer);
    remux_with_muxer(demuxer, &mut muxer, None, None, None)
}

/// Losslessly remuxes all supported packets from `demuxer` into a Matroska (`.mkv`) container.
pub fn remux_to_mkv<D: Demuxer, W: Write + Seek + Send>(
    demuxer: &mut D,
    writer: W,
) -> Result<RemuxStats> {
    let mut muxer = MkvMuxer::new(writer);
    remux_with_muxer(demuxer, &mut muxer, None, None, None)
}

/// Losslessly remuxes all supported packets from `demuxer` into a `WebM` (`.webm`) container.
pub fn remux_to_webm<D: Demuxer, W: Write + Seek + Send>(
    demuxer: &mut D,
    writer: W,
) -> Result<RemuxStats> {
    let mut muxer = WebmMuxer::new(writer);
    remux_with_muxer(demuxer, &mut muxer, None, None, None)
}

/// Losslessly remuxes an Opus/Vorbis audio stream from `demuxer` into an Ogg container.
pub fn remux_to_ogg<D: Demuxer, W: Write + Seek + Send>(
    demuxer: &mut D,
    writer: W,
) -> Result<RemuxStats> {
    let mut muxer = OggMuxer::new(writer);
    remux_with_muxer(demuxer, &mut muxer, None, None, None)
}

/// Losslessly remuxes a PCM audio stream from `demuxer` into a RIFF/WAVE (`.wav`) container.
pub fn remux_to_wav<D: Demuxer, W: Write + Seek + Send>(
    demuxer: &mut D,
    writer: W,
) -> Result<RemuxStats> {
    let mut muxer = WavMuxer::new(writer);
    remux_with_muxer(demuxer, &mut muxer, None, None, None)
}

/// Losslessly remuxes (and optionally keyframe-trims) `demuxer` according to `options`.
pub fn remux_with_options<D: Demuxer, W: Write + Seek + Send>(
    demuxer: &mut D,
    writer: W,
    options: RemuxOptions,
    cancel: Option<&CancellationToken>,
) -> Result<RemuxStats> {
    if let (Some(s), Some(e)) = (options.start_us, options.end_us)
        && e < s
    {
        return Err(MediaError::InvalidTimestamp(format!(
            "remux end_us ({e}) precedes start_us ({s})"
        )));
    }

    match options.container {
        RemuxContainer::Mp4 => {
            let mut muxer = Mp4Muxer::new(writer).with_faststart(options.faststart);
            remux_with_muxer(
                demuxer,
                &mut muxer,
                options.start_us,
                options.end_us,
                cancel,
            )
        }
        RemuxContainer::Mkv => {
            let mut muxer = MkvMuxer::new(writer);
            remux_with_muxer(
                demuxer,
                &mut muxer,
                options.start_us,
                options.end_us,
                cancel,
            )
        }
        RemuxContainer::Webm => {
            let mut muxer = WebmMuxer::new(writer);
            remux_with_muxer(
                demuxer,
                &mut muxer,
                options.start_us,
                options.end_us,
                cancel,
            )
        }
        RemuxContainer::Ogg => {
            let mut muxer = OggMuxer::new(writer);
            remux_with_muxer(
                demuxer,
                &mut muxer,
                options.start_us,
                options.end_us,
                cancel,
            )
        }
        RemuxContainer::Wav => {
            let mut muxer = WavMuxer::new(writer);
            remux_with_muxer(
                demuxer,
                &mut muxer,
                options.start_us,
                options.end_us,
                cancel,
            )
        }
    }
}

struct StreamCtx {
    out_id: StreamId,
    time_base: TimeBase,
    is_video: bool,
}

#[allow(clippy::too_many_lines)]
fn remux_with_muxer<D: Demuxer, M: Muxer>(
    demuxer: &mut D,
    muxer: &mut M,
    start_us: Option<i64>,
    end_us: Option<i64>,
    cancel: Option<&CancellationToken>,
) -> Result<RemuxStats> {
    let streams = demuxer.media_info().streams.clone();
    if streams.is_empty() {
        return Err(MediaError::InvalidData(
            "cannot remux media with zero streams".to_owned(),
        ));
    }

    let mut ctx_map: HashMap<StreamId, StreamCtx> = HashMap::with_capacity(streams.len());
    let mut anchor_stream: Option<(StreamId, TimeBase, bool)> = None;

    for stream in &streams {
        let out_id = muxer.add_stream(stream)?;
        let is_video = stream.media_type == MediaType::Video;
        if anchor_stream.is_none() || (is_video && !anchor_stream.is_some_and(|(_, _, v)| v)) {
            anchor_stream = Some((stream.id, stream.time_base, is_video));
        }
        ctx_map.insert(
            stream.id,
            StreamCtx {
                out_id,
                time_base: stream.time_base,
                is_video,
            },
        );
    }

    let trimmed = start_us.is_some_and(|s| s > 0);
    if let (Some(s_us), Some((anchor_id, anchor_tb, _))) =
        (start_us.filter(|&s| s > 0), anchor_stream)
    {
        let target = Timestamp::new(s_us, TimeBase::MICROSECONDS)
            .rescale_to(anchor_tb)
            .ok_or_else(|| {
                MediaError::InvalidTimestamp("remux start_us rescale overflow".to_owned())
            })?;
        demuxer.seek(anchor_id, target, SeekMode::KeyframeBefore)?;
    }

    muxer.write_header()?;

    let mut anchor_base_us: Option<i64> = if trimmed { None } else { Some(0) };
    let mut seen_anchor_keyframe = !trimmed;
    let mut finished_streams: HashSet<StreamId> = HashSet::new();
    let mut packets = 0_u64;
    let mut bytes = 0_u64;

    loop {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(MediaError::Cancelled);
        }

        match demuxer.next_packet() {
            Ok(mut pkt) => {
                let Some(ctx) = ctx_map.get(&pkt.stream_id) else {
                    continue;
                };
                if finished_streams.contains(&pkt.stream_id) {
                    continue;
                }

                let pkt_ts_ticks = pkt.pts.or(pkt.dts);
                let pkt_us = pkt_ts_ticks.and_then(|t| {
                    Timestamp::new(t, ctx.time_base)
                        .rescale_to(TimeBase::MICROSECONDS)
                        .map(|ts| ts.value)
                });

                if !seen_anchor_keyframe {
                    let is_anchor = anchor_stream.is_some_and(|(id, _, _)| id == pkt.stream_id);
                    if is_anchor && (!ctx.is_video || pkt.is_keyframe()) {
                        seen_anchor_keyframe = true;
                        anchor_base_us = Some(pkt_us.unwrap_or_else(|| start_us.unwrap_or(0)));
                    } else {
                        continue;
                    }
                }

                if let (Some(base_us), Some(p_us)) = (anchor_base_us, pkt_us)
                    && trimmed
                    && p_us < base_us
                {
                    continue;
                }

                if let (Some(e_us), Some(p_us)) = (end_us, pkt_us)
                    && p_us > e_us
                {
                    finished_streams.insert(pkt.stream_id);
                    if finished_streams.len() >= ctx_map.len() {
                        break;
                    }
                    continue;
                }

                if trimmed && let Some(base_us) = anchor_base_us.filter(|&b| b > 0) {
                    let base_ticks = Timestamp::new(base_us, TimeBase::MICROSECONDS)
                        .rescale_to(ctx.time_base)
                        .map_or(0, |ts| ts.value);
                    if let Some(pts) = pkt.pts {
                        pkt.pts = Some(pts.saturating_sub(base_ticks).max(0));
                    }
                    if let Some(dts) = pkt.dts {
                        let shifted = dts.saturating_sub(base_ticks).max(0);
                        pkt.dts = Some(pkt.pts.map_or(shifted, |p| shifted.min(p)));
                    }
                }

                let payload_len = pkt.data.len() as u64;
                pkt.stream_id = ctx.out_id;
                muxer.write_packet(&pkt)?;
                packets = packets.saturating_add(1);
                bytes = bytes.saturating_add(payload_len);
            }
            Err(MediaError::EndOfStream) => break,
            Err(err) => return Err(err),
        }
    }

    muxer.finalize()?;
    Ok(RemuxStats {
        streams: ctx_map.len(),
        packets,
        bytes,
    })
}

/// Opens `input` via automatic container detection and losslessly remuxes it into `output` (MP4).
pub fn remux_path_to_mp4(input: impl AsRef<Path>, output: impl AsRef<Path>) -> Result<RemuxStats> {
    let mut demuxer = open_demuxer(FileSource::open(input)?)?;
    let out_file = BufWriter::new(File::create(output)?);
    remux_to_mp4(&mut demuxer, out_file)
}

/// Opens `input` via automatic container detection and losslessly remuxes it into `output` (MKV).
pub fn remux_path_to_mkv(input: impl AsRef<Path>, output: impl AsRef<Path>) -> Result<RemuxStats> {
    let mut demuxer = open_demuxer(FileSource::open(input)?)?;
    let out_file = BufWriter::new(File::create(output)?);
    remux_to_mkv(&mut demuxer, out_file)
}

/// Opens `input` via automatic container detection and losslessly remuxes it into `output` (`WebM`).
pub fn remux_path_to_webm(input: impl AsRef<Path>, output: impl AsRef<Path>) -> Result<RemuxStats> {
    let mut demuxer = open_demuxer(FileSource::open(input)?)?;
    let out_file = BufWriter::new(File::create(output)?);
    remux_to_webm(&mut demuxer, out_file)
}

/// Opens `input` via automatic container detection and losslessly remuxes it into `output` (Ogg).
pub fn remux_path_to_ogg(input: impl AsRef<Path>, output: impl AsRef<Path>) -> Result<RemuxStats> {
    let mut demuxer = open_demuxer(FileSource::open(input)?)?;
    let out_file = BufWriter::new(File::create(output)?);
    remux_to_ogg(&mut demuxer, out_file)
}

/// Opens `input` via automatic container detection and losslessly remuxes its PCM stream into `output` (WAV).
pub fn remux_path_to_wav(input: impl AsRef<Path>, output: impl AsRef<Path>) -> Result<RemuxStats> {
    let mut demuxer = open_demuxer(FileSource::open(input)?)?;
    let out_file = BufWriter::new(File::create(output)?);
    remux_to_wav(&mut demuxer, out_file)
}

/// Opens `input` via automatic container detection and losslessly remuxes/trims it into `output`
/// according to `options`.
pub fn remux_path_with_options(
    input: impl AsRef<Path>,
    output: impl AsRef<Path>,
    options: RemuxOptions,
    cancel: Option<&CancellationToken>,
) -> Result<RemuxStats> {
    let mut demuxer = open_demuxer(FileSource::open(input)?)?;
    let out_file = BufWriter::new(File::create(output)?);
    remux_with_options(&mut demuxer, out_file, options, cancel)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use media_core::{FrameInfo, Packet};
    use media_io::MemorySource;
    use media_video::{PixelFormat, VideoFrame};

    use super::*;
    use crate::export::{ExportConfig, ExportSession};
    use crate::session::MediaSession;

    fn build_synthetic_mp4(frames: i64) -> Vec<u8> {
        let mut cursor = Cursor::new(Vec::new());
        let cfg = ExportConfig::new(64, 48, 30, 1);
        let mut session = ExportSession::new(&mut cursor, cfg).expect("export");
        let v_tb = TimeBase::new(1, 30).expect("v_tb");

        for i in 0..frames {
            let mut v_info = FrameInfo::new(v_tb);
            v_info.pts = Some(i);
            v_info.duration = Some(1);
            let mut vf = VideoFrame::allocate(64, 48, PixelFormat::Yuv420p, v_info).expect("vf");
            if let Some(y) = vf.buffer.planes_mut().get_mut(0) {
                y.data_mut().fill(if i < frames / 2 { 40 } else { 200 });
            }
            for idx in 1..=2 {
                if let Some(uv) = vf.buffer.planes_mut().get_mut(idx) {
                    uv.data_mut().fill(128);
                }
            }
            session.push_video(&vf, None).expect("push");
        }
        session.finish(None).expect("finish");
        cursor.into_inner()
    }

    #[test]
    fn remux_mp4_to_mkv_and_back_preserves_streams() {
        let mp4 = build_synthetic_mp4(15);
        let mut demux_mp4 = open_demuxer(MemorySource::from_vec(mp4)).expect("demux mp4");
        let mut mkv_cursor = Cursor::new(Vec::new());
        let stats_mkv = remux_to_mkv(&mut demux_mp4, &mut mkv_cursor).expect("remux mkv");
        assert_eq!(stats_mkv.packets, 15);
        assert!(stats_mkv.bytes > 0);

        let mut demux_mkv =
            open_demuxer(MemorySource::from_vec(mkv_cursor.into_inner())).expect("demux mkv");
        let mut mp4_out = Cursor::new(Vec::new());
        let stats_mp4 = remux_with_options(
            &mut demux_mkv,
            &mut mp4_out,
            RemuxOptions::new(RemuxContainer::Mp4).with_faststart(true),
            None,
        )
        .expect("remux mp4 faststart");
        assert_eq!(stats_mp4.packets, 15);

        let mut session =
            MediaSession::open_mp4_builtin(MemorySource::from_vec(mp4_out.into_inner()))
                .expect("reopen");
        assert_eq!(session.media_info().streams.len(), 2);
        let mut count = 0_usize;
        while session.next_frame().is_ok() {
            count += 1;
        }
        assert_eq!(count, 15);
    }

    #[test]
    fn remux_with_options_trims_keyframe_range_and_rebases_pts() {
        let mp4 = build_synthetic_mp4(30); // 1.0s at 30fps
        let mut demuxer = open_demuxer(MemorySource::from_vec(mp4)).expect("demux");
        let mut out = Cursor::new(Vec::new());
        let opts = RemuxOptions::new(RemuxContainer::Mp4)
            .with_faststart(true)
            .with_range_us(Some(333_333), Some(700_000));
        let stats = remux_with_options(&mut demuxer, &mut out, opts, None).expect("trim remux");
        assert!(stats.packets > 0 && stats.packets <= 30);

        let mut out_demux =
            open_demuxer(MemorySource::from_vec(out.into_inner())).expect("open trimmed");
        let first_pkt: Packet = out_demux.next_packet().expect("first pkt");
        assert!(first_pkt.is_keyframe());
        assert_eq!(first_pkt.pts, Some(0));
    }

    #[test]
    fn remux_with_options_rejects_inverted_range_and_respects_cancel() {
        let mp4 = build_synthetic_mp4(10);
        let mut demuxer = open_demuxer(MemorySource::from_vec(mp4.clone())).expect("demux");
        let mut out = Cursor::new(Vec::new());
        let bad =
            RemuxOptions::new(RemuxContainer::Mp4).with_range_us(Some(500_000), Some(100_000));
        assert!(remux_with_options(&mut demuxer, &mut out, bad, None).is_err());

        let mut demuxer2 = open_demuxer(MemorySource::from_vec(mp4)).expect("demux2");
        let cancel = CancellationToken::new();
        cancel.cancel();
        let err = remux_with_options(
            &mut demuxer2,
            &mut out,
            RemuxOptions::new(RemuxContainer::Mkv),
            Some(&cancel),
        )
        .expect_err("cancelled");
        assert!(matches!(err, MediaError::Cancelled));
    }
}
