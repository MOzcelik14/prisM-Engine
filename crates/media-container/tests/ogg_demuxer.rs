//! Integration tests for Ogg (`OggS`) demuxer.

use media_container::{Demuxer, ProbeConfidence, SeekMode, open_demuxer, probe_container};
use media_core::{CodecId, MediaError, Timestamp};
use media_io::MemorySource;

fn build_ogg_page(granule: u64, seq: u32, payload: &[u8], flags: u8) -> Vec<u8> {
    let mut page = Vec::new();
    page.extend_from_slice(b"OggS");
    page.push(0); // version
    page.push(flags);
    page.extend_from_slice(&granule.to_le_bytes());
    page.extend_from_slice(&1_u32.to_le_bytes()); // serial
    page.extend_from_slice(&seq.to_le_bytes());
    page.extend_from_slice(&0_u32.to_le_bytes()); // crc
    page.push(1); // 1 segment
    page.push(u8::try_from(payload.len()).expect("short payload"));
    page.extend_from_slice(payload);
    page
}

#[test]
fn ogg_demuxer_probes_reads_and_seeks_opus() {
    let mut opus_head = Vec::from(&b"OpusHead"[..]);
    opus_head.extend_from_slice(&[1, 2, 0, 0, 0x80, 0xBB, 0, 0, 0, 0, 0]); // 48kHz stereo

    let mut opus_tags = Vec::from(&b"OpusTags"[..]);
    opus_tags.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0]);

    let mut raw = Vec::new();
    raw.extend_from_slice(&build_ogg_page(0, 0, &opus_head, 0x02));
    raw.extend_from_slice(&build_ogg_page(0, 1, &opus_tags, 0x00));
    raw.extend_from_slice(&build_ogg_page(960, 2, &[0xF8, 0x01, 0x02], 0x00));
    raw.extend_from_slice(&build_ogg_page(1920, 3, &[0xF8, 0x03, 0x04], 0x04));

    let probed = probe_container(&raw[..16]);
    assert_eq!(probed.format_name, "ogg");
    assert_eq!(probed.confidence, ProbeConfidence::High);

    let mut demux = open_demuxer(MemorySource::from_vec(raw)).expect("open ogg");
    assert_eq!(demux.format_name(), "ogg");
    let (sid, tb) = {
        let s = &demux.media_info().streams[0];
        assert_eq!(s.codec.codec_id, CodecId::Opus);
        (s.id, s.time_base)
    };

    let p1 = demux.next_packet().expect("pkt 1");
    assert_eq!(p1.pts, Some(960));
    let p2 = demux.next_packet().expect("pkt 2");
    assert_eq!(p2.pts, Some(1920));
    assert!(matches!(demux.next_packet(), Err(MediaError::EndOfStream)));

    demux
        .seek(sid, Timestamp::new(960, tb), SeekMode::KeyframeBefore)
        .expect("seek");
    let p_seek = demux.next_packet().expect("pkt after seek");
    assert_eq!(p_seek.pts, Some(960));
}
