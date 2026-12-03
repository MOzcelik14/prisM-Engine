//! Integration tests for raw MP3 demuxer.

use media_container::{Demuxer, ProbeConfidence, SeekMode, open_demuxer, probe_container};
use media_core::{CodecId, MediaError, Timestamp};
use media_io::MemorySource;

#[test]
fn mp3_demuxer_probes_skips_id3v2_reads_and_seeks() {
    // 48 kHz, 128 kbps, MPEG-1 Layer III, stereo -> frame_size = 144 * 128000 / 48000 = 384 bytes
    let hdr = [0xFF_u8, 0xFB, 0x94, 0x00];
    let mut frame = Vec::from(hdr);
    frame.resize(384, 0xAA);

    let mut raw = Vec::new();
    raw.extend_from_slice(b"ID3\x03\x00\x00\x00\x00\x00\x04"); // 4-byte ID3v2 payload
    raw.extend_from_slice(&[0_u8; 4]);
    raw.extend_from_slice(&frame);
    raw.extend_from_slice(&frame);

    let probed = probe_container(&raw[..16]);
    assert_eq!(probed.format_name, "mp3");
    assert_eq!(probed.confidence, ProbeConfidence::High);

    let mut demux = open_demuxer(MemorySource::from_vec(raw)).expect("open mp3");
    assert_eq!(demux.format_name(), "mp3");
    let (sid, tb) = {
        let s = &demux.media_info().streams[0];
        assert_eq!(s.codec.codec_id, CodecId::Mp3);
        (s.id, s.time_base)
    };

    let p1 = demux.next_packet().expect("pkt 1");
    assert_eq!(p1.pts, Some(0));
    assert_eq!(p1.data.len(), 384);

    let p2 = demux.next_packet().expect("pkt 2");
    assert_eq!(p2.pts, Some(1152));
    assert!(matches!(demux.next_packet(), Err(MediaError::EndOfStream)));

    demux
        .seek(sid, Timestamp::new(1152, tb), SeekMode::KeyframeBefore)
        .expect("seek");
    let p_seek = demux.next_packet().expect("pkt after seek");
    assert_eq!(p_seek.pts, Some(1152));
}
