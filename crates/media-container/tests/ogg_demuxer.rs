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

#[test]
fn ogg_demuxer_probes_and_reads_vorbis_headers() {
    let mut vorbis_id = Vec::from(&b"\x01vorbis"[..]);
    vorbis_id.extend_from_slice(&0_u32.to_le_bytes()); // version = 0
    vorbis_id.push(2); // channels = 2
    vorbis_id.extend_from_slice(&44_100_u32.to_le_bytes()); // sample_rate
    vorbis_id.extend_from_slice(&[0; 12]); // bitrates
    vorbis_id.push(0x88); // blocksize 0/1
    vorbis_id.push(1); // framing

    let mut vorbis_comment = Vec::from(&b"\x03vorbis"[..]);
    vorbis_comment.extend_from_slice(&[0; 8]);

    let mut vorbis_setup = Vec::from(&b"\x05vorbis"[..]);
    vorbis_setup.extend_from_slice(&[0x01, 0x02, 0x03]);

    let mut raw = Vec::new();
    raw.extend_from_slice(&build_ogg_page(0, 0, &vorbis_id, 0x02));
    raw.extend_from_slice(&build_ogg_page(0, 1, &vorbis_comment, 0x00));
    raw.extend_from_slice(&build_ogg_page(0, 2, &vorbis_setup, 0x00));
    raw.extend_from_slice(&build_ogg_page(1024, 3, &[0xAA, 0xBB], 0x04));

    let mut demux = open_demuxer(MemorySource::from_vec(raw)).expect("open vorbis ogg");
    let stream = &demux.media_info().streams[0];
    assert_eq!(stream.codec.codec_id, CodecId::Vorbis);
    let audio = stream.codec.audio.as_ref().expect("audio params");
    assert_eq!(audio.sample_rate, 44_100);
    assert_eq!(audio.channels, 2);
    assert!(stream.codec.extra_data.starts_with(b"\x01vorbis"));
    assert!(stream.codec.extra_data.ends_with(&[0x01, 0x02, 0x03]));

    let p1 = demux.next_packet().expect("audio pkt 1");
    assert_eq!(p1.pts, Some(1024));
    assert_eq!(p1.data, vec![0xAA, 0xBB]);
}
