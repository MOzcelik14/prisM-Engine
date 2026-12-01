//! Integration tests for `media-container` MP4/MOV probing and demuxing.

#![allow(clippy::similar_names)]

use std::io::Cursor;
use std::time::Duration;

use media_container::{Demuxer, Mp4Demuxer, ProbeConfidence, SeekMode, probe_mp4};
use media_core::{CodecId, MediaError, MediaType, StreamId, TimeBase, Timestamp};
use media_io::{MemorySource, StreamSource};

fn make_box(fourcc: [u8; 4], payload: &[u8]) -> Vec<u8> {
    let total = u32::try_from(8 + payload.len()).unwrap();
    let mut out = Vec::with_capacity(total as usize);
    out.extend_from_slice(&total.to_be_bytes());
    out.extend_from_slice(&fourcc);
    out.extend_from_slice(payload);
    out
}

fn make_full_box(fourcc: [u8; 4], version: u8, flags: u32, payload: &[u8]) -> Vec<u8> {
    let mut full = Vec::with_capacity(4 + payload.len());
    full.push(version);
    full.extend_from_slice(&flags.to_be_bytes()[1..4]);
    full.extend_from_slice(payload);
    make_box(fourcc, &full)
}

fn build_video_trak(chunk_off: u32) -> Vec<u8> {
    let mut tkhd = Vec::new();
    tkhd.extend_from_slice(&[0_u8; 8]);
    tkhd.extend_from_slice(&1_u32.to_be_bytes());
    tkhd.extend_from_slice(&0_u32.to_be_bytes());
    tkhd.extend_from_slice(&1000_u32.to_be_bytes());
    tkhd.extend_from_slice(&[0_u8; 52]);
    tkhd.extend_from_slice(&(320_u32 << 16).to_be_bytes());
    tkhd.extend_from_slice(&(240_u32 << 16).to_be_bytes());
    let tkhd_box = make_full_box(*b"tkhd", 0, 3, &tkhd);

    let mut mdhd = Vec::new();
    mdhd.extend_from_slice(&[0_u8; 8]);
    mdhd.extend_from_slice(&90_000_u32.to_be_bytes());
    mdhd.extend_from_slice(&90_000_u32.to_be_bytes());
    let mdhd_box = make_full_box(*b"mdhd", 0, 0, &mdhd);

    let mut hdlr = vec![0_u8; 4];
    hdlr.extend_from_slice(b"vide");
    let hdlr_box = make_full_box(*b"hdlr", 0, 0, &hdlr);

    let avcc = make_box(*b"avcC", &[0x01, 0x64, 0x00, 0x1E]);
    let mut avc1_p = vec![0_u8; 8 + 16];
    avc1_p.extend_from_slice(&320_u16.to_be_bytes());
    avc1_p.extend_from_slice(&240_u16.to_be_bytes());
    avc1_p.extend_from_slice(&[0_u8; 50]);
    avc1_p.extend_from_slice(&avcc);
    let avc1_box = make_box(*b"avc1", &avc1_p);

    let mut stsd_p = Vec::new();
    stsd_p.extend_from_slice(&1_u32.to_be_bytes());
    stsd_p.extend_from_slice(&avc1_box);
    let stsd = make_full_box(*b"stsd", 0, 0, &stsd_p);

    let mut stts_p = Vec::new();
    stts_p.extend_from_slice(&1_u32.to_be_bytes());
    stts_p.extend_from_slice(&3_u32.to_be_bytes());
    stts_p.extend_from_slice(&30_000_u32.to_be_bytes());
    let stts = make_full_box(*b"stts", 0, 0, &stts_p);

    let mut ctts_p = Vec::new();
    ctts_p.extend_from_slice(&3_u32.to_be_bytes());
    for off in [0_i32, 30_000, -30_000] {
        ctts_p.extend_from_slice(&1_u32.to_be_bytes());
        ctts_p.extend_from_slice(&off.to_be_bytes());
    }
    let ctts = make_full_box(*b"ctts", 1, 0, &ctts_p);

    let mut stsc_p = Vec::new();
    stsc_p.extend_from_slice(&1_u32.to_be_bytes());
    stsc_p.extend_from_slice(&1_u32.to_be_bytes());
    stsc_p.extend_from_slice(&3_u32.to_be_bytes());
    stsc_p.extend_from_slice(&1_u32.to_be_bytes());
    let stsc = make_full_box(*b"stsc", 0, 0, &stsc_p);

    let mut stsz_p = Vec::new();
    stsz_p.extend_from_slice(&0_u32.to_be_bytes());
    stsz_p.extend_from_slice(&3_u32.to_be_bytes());
    for sz in [4_u32, 3, 5] {
        stsz_p.extend_from_slice(&sz.to_be_bytes());
    }
    let stsz = make_full_box(*b"stsz", 0, 0, &stsz_p);

    let mut stco_p = Vec::new();
    stco_p.extend_from_slice(&1_u32.to_be_bytes());
    stco_p.extend_from_slice(&chunk_off.to_be_bytes());
    let stco = make_full_box(*b"stco", 0, 0, &stco_p);

    let mut stss_p = Vec::new();
    stss_p.extend_from_slice(&2_u32.to_be_bytes());
    stss_p.extend_from_slice(&1_u32.to_be_bytes());
    stss_p.extend_from_slice(&3_u32.to_be_bytes());
    let stss = make_full_box(*b"stss", 0, 0, &stss_p);

    let mut stbl_p = Vec::new();
    for b in [stsd, stts, ctts, stsc, stsz, stco, stss] {
        stbl_p.extend_from_slice(&b);
    }
    let minf = make_box(*b"minf", &make_box(*b"stbl", &stbl_p));
    let mut mdia_p = Vec::new();
    mdia_p.extend_from_slice(&mdhd_box);
    mdia_p.extend_from_slice(&hdlr_box);
    mdia_p.extend_from_slice(&minf);
    let mut trak_p = Vec::new();
    trak_p.extend_from_slice(&tkhd_box);
    trak_p.extend_from_slice(&make_box(*b"mdia", &mdia_p));
    make_box(*b"trak", &trak_p)
}

fn build_audio_trak(chunk_off: u32) -> Vec<u8> {
    let mut tkhd = Vec::new();
    tkhd.extend_from_slice(&[0_u8; 8]);
    tkhd.extend_from_slice(&2_u32.to_be_bytes());
    tkhd.extend_from_slice(&0_u32.to_be_bytes());
    tkhd.extend_from_slice(&1000_u32.to_be_bytes());
    tkhd.extend_from_slice(&[0_u8; 52 + 8]);
    let tkhd_box = make_full_box(*b"tkhd", 0, 3, &tkhd);

    let mut mdhd = Vec::new();
    mdhd.extend_from_slice(&[0_u8; 8]);
    mdhd.extend_from_slice(&48_000_u32.to_be_bytes());
    mdhd.extend_from_slice(&48_000_u32.to_be_bytes());
    let mdhd_box = make_full_box(*b"mdhd", 0, 0, &mdhd);

    let mut hdlr = vec![0_u8; 4];
    hdlr.extend_from_slice(b"soun");
    let hdlr_box = make_full_box(*b"hdlr", 0, 0, &hdlr);

    let mut esds_desc = Vec::new();
    // ES_Descriptor (0x03), len = 25 (3 + 19 + 3)
    esds_desc.extend_from_slice(&[0x03, 25, 0x00, 0x02, 0x00]);
    // DecoderConfigDescriptor (0x04), len = 17 (13 + 4), objectTypeIndication=0x40 (MPEG-4 Audio)
    esds_desc.extend_from_slice(&[0x04, 17, 0x40, 0x15, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    // DecoderSpecificInfo (0x05), len = 2, AudioSpecificConfig = 0x11, 0x90 (AAC-LC 48kHz stereo)
    esds_desc.extend_from_slice(&[0x05, 2, 0x11, 0x90]);
    // SLConfigDescriptor (0x06), len = 1
    esds_desc.extend_from_slice(&[0x06, 1, 0x02]);
    let esds_box = make_full_box(*b"esds", 0, 0, &esds_desc);

    let mut mp4a_p = vec![0_u8; 8 + 8];
    mp4a_p.extend_from_slice(&2_u16.to_be_bytes());
    mp4a_p.extend_from_slice(&16_u16.to_be_bytes());
    mp4a_p.extend_from_slice(&[0_u8; 4]);
    mp4a_p.extend_from_slice(&(48_000_u32 << 16).to_be_bytes());
    mp4a_p.extend_from_slice(&esds_box);
    let mp4a_box = make_box(*b"mp4a", &mp4a_p);
    let mut stsd_p = Vec::new();
    stsd_p.extend_from_slice(&1_u32.to_be_bytes());
    stsd_p.extend_from_slice(&mp4a_box);
    let stsd = make_full_box(*b"stsd", 0, 0, &stsd_p);

    let mut stts_p = Vec::new();
    stts_p.extend_from_slice(&1_u32.to_be_bytes());
    stts_p.extend_from_slice(&2_u32.to_be_bytes());
    stts_p.extend_from_slice(&24_000_u32.to_be_bytes());
    let stts = make_full_box(*b"stts", 0, 0, &stts_p);

    let mut stsc_p = Vec::new();
    stsc_p.extend_from_slice(&1_u32.to_be_bytes());
    stsc_p.extend_from_slice(&1_u32.to_be_bytes());
    stsc_p.extend_from_slice(&2_u32.to_be_bytes());
    stsc_p.extend_from_slice(&1_u32.to_be_bytes());
    let stsc = make_full_box(*b"stsc", 0, 0, &stsc_p);

    let mut stsz_p = Vec::new();
    stsz_p.extend_from_slice(&2_u32.to_be_bytes());
    stsz_p.extend_from_slice(&2_u32.to_be_bytes());
    let stsz = make_full_box(*b"stsz", 0, 0, &stsz_p);

    let mut stco_p = Vec::new();
    stco_p.extend_from_slice(&1_u32.to_be_bytes());
    stco_p.extend_from_slice(&chunk_off.to_be_bytes());
    let stco = make_full_box(*b"stco", 0, 0, &stco_p);

    let mut stbl_p = Vec::new();
    for b in [stsd, stts, stsc, stsz, stco] {
        stbl_p.extend_from_slice(&b);
    }
    let minf = make_box(*b"minf", &make_box(*b"stbl", &stbl_p));
    let mut mdia_p = Vec::new();
    mdia_p.extend_from_slice(&mdhd_box);
    mdia_p.extend_from_slice(&hdlr_box);
    mdia_p.extend_from_slice(&minf);
    let mut trak_p = Vec::new();
    trak_p.extend_from_slice(&tkhd_box);
    trak_p.extend_from_slice(&make_box(*b"mdia", &mdia_p));
    make_box(*b"trak", &trak_p)
}

fn build_synthetic_mp4() -> Vec<u8> {
    let ftyp = make_box(*b"ftyp", b"isom\x00\x00\x02\x00isomavc1");

    let mut mdat_payload = Vec::new();
    mdat_payload.extend_from_slice(b"VID0");
    mdat_payload.extend_from_slice(b"VID");
    mdat_payload.extend_from_slice(b"VID22");
    mdat_payload.extend_from_slice(b"A0");
    mdat_payload.extend_from_slice(b"A1");
    let mdat = make_box(*b"mdat", &mdat_payload);

    let build_moov = |video_off: u32, audio_off: u32| -> Vec<u8> {
        let mut mvhd_p = Vec::new();
        mvhd_p.extend_from_slice(&0_u32.to_be_bytes());
        mvhd_p.extend_from_slice(&0_u32.to_be_bytes());
        mvhd_p.extend_from_slice(&1000_u32.to_be_bytes());
        mvhd_p.extend_from_slice(&1000_u32.to_be_bytes());
        let mvhd = make_full_box(*b"mvhd", 0, 0, &mvhd_p);

        let mut moov_p = Vec::new();
        moov_p.extend_from_slice(&mvhd);
        moov_p.extend_from_slice(&build_video_trak(video_off));
        moov_p.extend_from_slice(&build_audio_trak(audio_off));
        make_box(*b"moov", &moov_p)
    };

    let moov_len = build_moov(0, 0).len();
    let mdat_payload_offset = u32::try_from(ftyp.len() + moov_len + 8).unwrap();
    let moov = build_moov(mdat_payload_offset, mdat_payload_offset + 12);

    let mut file = Vec::new();
    file.extend_from_slice(&ftyp);
    file.extend_from_slice(&moov);
    file.extend_from_slice(&mdat);
    file
}

#[test]
fn probe_mp4_detects_mp4_mov_and_invalid() {
    let mp4 = probe_mp4(b"\x00\x00\x00\x18ftypisom");
    assert_eq!(mp4.format_name, "mp4");
    assert_eq!(mp4.confidence, ProbeConfidence::High);

    let mov = probe_mp4(b"\x00\x00\x00\x14ftypqt  ");
    assert_eq!(mov.format_name, "mov");
    assert_eq!(mov.confidence, ProbeConfidence::High);

    let weak = probe_mp4(b"\x00\x00\x00\x20moov");
    assert_eq!(weak.confidence, ProbeConfidence::Low);

    let none = probe_mp4(b"RIFF\x00\x00\x00\x00");
    assert_eq!(none.confidence, ProbeConfidence::None);
}

#[test]
fn mp4_demuxer_reads_metadata_packets_and_seeks() {
    let bytes = build_synthetic_mp4();
    let mut demuxer = Mp4Demuxer::open(MemorySource::from_vec(bytes)).unwrap();

    assert_eq!(demuxer.format_name(), "mp4");
    let info = demuxer.media_info();
    assert_eq!(info.duration, Some(Duration::from_secs(1)));
    assert_eq!(info.streams.len(), 2);

    let v_stream = info.video_streams().next().unwrap();
    assert_eq!(v_stream.id, StreamId(1));
    assert_eq!(v_stream.media_type, MediaType::Video);
    assert_eq!(v_stream.codec.codec_id, CodecId::H264);
    assert_eq!(v_stream.codec.extra_data, vec![0x01, 0x64, 0x00, 0x1E]);
    assert_eq!(v_stream.codec.video.as_ref().unwrap().width, 320);
    assert_eq!(v_stream.codec.video.as_ref().unwrap().height, 240);

    let a_stream = info.audio_streams().next().unwrap();
    assert_eq!(a_stream.id, StreamId(2));
    assert_eq!(a_stream.codec.codec_id, CodecId::Aac);
    assert_eq!(a_stream.codec.extra_data, vec![0x11, 0x90]);
    assert_eq!(a_stream.codec.audio.as_ref().unwrap().sample_rate, 48_000);
    assert_eq!(a_stream.codec.audio.as_ref().unwrap().channels, 2);

    // Read all 5 packets in DTS order: V0(0s), A0(0s), V1(0.333s), A1(0.5s), V2(0.666s)
    let mut packets = Vec::new();
    loop {
        match demuxer.next_packet() {
            Ok(pkt) => packets.push(pkt),
            Err(MediaError::EndOfStream) => break,
            Err(e) => panic!("unexpected demux error: {e}"),
        }
    }
    assert_eq!(packets.len(), 5);
    assert_eq!(packets[0].data, b"VID0");
    assert!(packets[0].is_keyframe());
    assert_eq!(packets[0].pts, Some(0));

    assert_eq!(packets[1].data, b"A0");
    assert_eq!(packets[2].data, b"VID");
    assert!(!packets[2].is_keyframe());
    assert_eq!(packets[2].dts, Some(30_000));
    assert_eq!(packets[2].pts, Some(60_000)); // ctts +30000

    assert_eq!(packets[3].data, b"A1");
    assert_eq!(packets[4].data, b"VID22");
    assert!(packets[4].is_keyframe());
    assert_eq!(packets[4].dts, Some(60_000));
    assert_eq!(packets[4].pts, Some(30_000)); // ctts -30000

    // Seek KeyframeBefore at 500ms -> V2 has pts=30000 (333ms) <= 500ms and is a keyframe!
    let target = Timestamp::new(500, TimeBase::MILLIS);
    demuxer
        .seek(StreamId(1), target, SeekMode::KeyframeBefore)
        .unwrap();
    let after_seek = demuxer.next_packet().unwrap();
    assert_eq!(after_seek.stream_id, StreamId(2)); // A1 at 500ms (or V2 at 333ms) -> wait, V2 dts=60000 (0.666s), A1 dts=24000 (0.5s)
    // A1 has pts=24000 (500ms >= 333ms) and dts=500ms < V2 dts=666ms, so A1 comes first, then V2!
    assert_eq!(after_seek.data, b"A1");
    let next_v = demuxer.next_packet().unwrap();
    assert_eq!(next_v.data, b"VID22");
}

#[test]
fn mp4_demuxer_rejects_malformed_and_truncated_inputs() {
    // Missing moov
    let only_ftyp = make_box(*b"ftyp", b"isom\x00\x00\x02\x00");
    assert!(matches!(
        Mp4Demuxer::open(MemorySource::from_vec(only_ftyp)),
        Err(MediaError::InvalidData(_))
    ));

    // Invalid box size (< 8)
    let bad_box = [0x00, 0x00, 0x00, 0x04, b'f', b't', b'y', b'p'];
    assert!(matches!(
        Mp4Demuxer::open(MemorySource::from_slice(&bad_box)),
        Err(MediaError::InvalidData(_))
    ));

    // Non-seekable stream rejected cleanly
    let stream = StreamSource::new(Cursor::new(vec![0_u8; 16]));
    assert!(matches!(
        Mp4Demuxer::open(stream),
        Err(MediaError::UnsupportedFormat(_))
    ));
}

fn build_empty_stbl_video_trak() -> Vec<u8> {
    let mut tkhd = vec![0_u8; 8];
    tkhd.extend_from_slice(&1_u32.to_be_bytes());
    tkhd.extend_from_slice(&0_u32.to_be_bytes());
    tkhd.extend_from_slice(&0_u32.to_be_bytes());
    tkhd.extend_from_slice(&[0_u8; 52]);
    tkhd.extend_from_slice(&(64_u32 << 16).to_be_bytes());
    tkhd.extend_from_slice(&(64_u32 << 16).to_be_bytes());
    let tkhd_box = make_full_box(*b"tkhd", 0, 3, &tkhd);

    let mut mdhd = vec![0_u8; 8];
    mdhd.extend_from_slice(&90_000_u32.to_be_bytes());
    mdhd.extend_from_slice(&0_u32.to_be_bytes());
    let mdhd_box = make_full_box(*b"mdhd", 0, 0, &mdhd);

    let mut hdlr = vec![0_u8; 4];
    hdlr.extend_from_slice(b"vide");
    let hdlr_box = make_full_box(*b"hdlr", 0, 0, &hdlr);

    let avcc = make_box(*b"avcC", &[0x01, 0x64, 0x00, 0x1E]);
    let mut avc1_p = vec![0_u8; 24];
    avc1_p.extend_from_slice(&64_u16.to_be_bytes());
    avc1_p.extend_from_slice(&64_u16.to_be_bytes());
    avc1_p.extend_from_slice(&[0_u8; 50]);
    avc1_p.extend_from_slice(&avcc);
    let mut stsd_p = 1_u32.to_be_bytes().to_vec();
    stsd_p.extend_from_slice(&make_box(*b"avc1", &avc1_p));
    let stsd = make_full_box(*b"stsd", 0, 0, &stsd_p);

    let stts = make_full_box(*b"stts", 0, 0, &0_u32.to_be_bytes());
    let stsc = make_full_box(*b"stsc", 0, 0, &0_u32.to_be_bytes());
    let mut stsz_p = 0_u32.to_be_bytes().to_vec();
    stsz_p.extend_from_slice(&0_u32.to_be_bytes());
    let stsz = make_full_box(*b"stsz", 0, 0, &stsz_p);
    let stco = make_full_box(*b"stco", 0, 0, &0_u32.to_be_bytes());

    let mut stbl_p = Vec::new();
    for b in [stsd, stts, stsc, stsz, stco] {
        stbl_p.extend_from_slice(&b);
    }
    let minf = make_box(*b"minf", &make_box(*b"stbl", &stbl_p));
    let mut mdia_p = Vec::new();
    mdia_p.extend_from_slice(&mdhd_box);
    mdia_p.extend_from_slice(&hdlr_box);
    mdia_p.extend_from_slice(&minf);
    let mut trak_p = Vec::new();
    trak_p.extend_from_slice(&tkhd_box);
    trak_p.extend_from_slice(&make_box(*b"mdia", &mdia_p));
    make_box(*b"trak", &trak_p)
}

fn build_fmp4_fragment(seq: u32, base_dts: u64, samples: &[(&[u8], i32)]) -> Vec<u8> {
    let mut mdat_payload = Vec::new();
    for (bytes, _) in samples {
        mdat_payload.extend_from_slice(bytes);
    }
    let mdat = make_box(*b"mdat", &mdat_payload);

    let build_moof = |data_offset: i32| -> Vec<u8> {
        let mfhd = make_full_box(*b"mfhd", 0, 0, &seq.to_be_bytes());
        let tfhd = make_full_box(*b"tfhd", 0, 0x02_0000, &1_u32.to_be_bytes());
        let tfdt = make_full_box(*b"tfdt", 1, 0, &base_dts.to_be_bytes());

        let trun_flags = 0x00_0001_u32 | 0x00_0004 | 0x00_0200 | 0x00_0800;
        let mut trun_p = Vec::new();
        trun_p.extend_from_slice(&(u32::try_from(samples.len()).unwrap()).to_be_bytes());
        trun_p.extend_from_slice(&data_offset.to_be_bytes());
        trun_p.extend_from_slice(&0x0200_0000_u32.to_be_bytes()); // first_sample_flags = keyframe
        for &(bytes, cts_off) in samples {
            trun_p.extend_from_slice(&(u32::try_from(bytes.len()).unwrap()).to_be_bytes());
            trun_p.extend_from_slice(&cts_off.to_be_bytes());
        }
        let trun = make_full_box(*b"trun", 1, trun_flags, &trun_p);

        let mut traf_p = Vec::new();
        traf_p.extend_from_slice(&tfhd);
        traf_p.extend_from_slice(&tfdt);
        traf_p.extend_from_slice(&trun);
        let traf = make_box(*b"traf", &traf_p);

        let mut moof_p = Vec::new();
        moof_p.extend_from_slice(&mfhd);
        moof_p.extend_from_slice(&traf);
        make_box(*b"moof", &moof_p)
    };

    let moof_len = build_moof(0).len();
    let moof = build_moof(i32::try_from(moof_len + 8).unwrap());
    let mut frag = Vec::with_capacity(moof.len() + mdat.len());
    frag.extend_from_slice(&moof);
    frag.extend_from_slice(&mdat);
    frag
}

#[test]
fn mp4_demuxer_reads_fragmented_mp4_and_seeks_across_fragments() {
    let ftyp = make_box(*b"ftyp", b"isom\x00\x00\x02\x00isomiso6mp41");

    let mut mvhd_p = vec![0_u8; 8];
    mvhd_p.extend_from_slice(&1000_u32.to_be_bytes());
    mvhd_p.extend_from_slice(&0_u32.to_be_bytes());
    let mvhd = make_full_box(*b"mvhd", 0, 0, &mvhd_p);

    let mehd = make_full_box(*b"mehd", 0, 0, &1000_u32.to_be_bytes());
    let mut trex_p = Vec::new();
    trex_p.extend_from_slice(&1_u32.to_be_bytes()); // track_id
    trex_p.extend_from_slice(&1_u32.to_be_bytes()); // default_sample_description_index
    trex_p.extend_from_slice(&22_500_u32.to_be_bytes()); // default_sample_duration (0.25s)
    trex_p.extend_from_slice(&0_u32.to_be_bytes());
    trex_p.extend_from_slice(&0x0101_0000_u32.to_be_bytes()); // default_sample_flags = non-sync
    let trex = make_full_box(*b"trex", 0, 0, &trex_p);
    let mut mvex_p = Vec::new();
    mvex_p.extend_from_slice(&mehd);
    mvex_p.extend_from_slice(&trex);
    let mvex = make_box(*b"mvex", &mvex_p);

    let mut moov_p = Vec::new();
    moov_p.extend_from_slice(&mvhd);
    moov_p.extend_from_slice(&build_empty_stbl_video_trak());
    moov_p.extend_from_slice(&mvex);
    let moov = make_box(*b"moov", &moov_p);

    let frag1 = build_fmp4_fragment(1, 0, &[(b"F1K0", 0), (b"F1N", -5_000)]);
    let frag2 = build_fmp4_fragment(2, 45_000, &[(b"F2K00", 5_000), (b"F2N1", 0)]);

    let mut file = Vec::new();
    file.extend_from_slice(&ftyp);
    file.extend_from_slice(&moov);
    file.extend_from_slice(&frag1);
    file.extend_from_slice(&frag2);

    let mut demuxer = Mp4Demuxer::open(MemorySource::from_vec(file)).unwrap();
    assert_eq!(demuxer.media_info().duration, Some(Duration::from_secs(1)));

    let mut pkts = Vec::new();
    loop {
        match demuxer.next_packet() {
            Ok(pkt) => pkts.push(pkt),
            Err(MediaError::EndOfStream) => break,
            Err(e) => panic!("unexpected fMP4 demux error: {e}"),
        }
    }
    assert_eq!(pkts.len(), 4);
    assert_eq!(pkts[0].data, b"F1K0");
    assert!(pkts[0].is_keyframe());
    assert_eq!(pkts[0].dts, Some(0));
    assert_eq!(pkts[0].pts, Some(0));

    assert_eq!(pkts[1].data, b"F1N");
    assert!(!pkts[1].is_keyframe());
    assert_eq!(pkts[1].dts, Some(22_500));
    assert_eq!(pkts[1].pts, Some(17_500));

    assert_eq!(pkts[2].data, b"F2K00");
    assert!(pkts[2].is_keyframe());
    assert_eq!(pkts[2].dts, Some(45_000));
    assert_eq!(pkts[2].pts, Some(50_000));

    assert_eq!(pkts[3].data, b"F2N1");
    assert!(!pkts[3].is_keyframe());
    assert_eq!(pkts[3].dts, Some(67_500));
    assert_eq!(pkts[3].pts, Some(67_500));

    // Seek to 600ms (54000 ticks @ 90kHz) -> lands on fragment 2 keyframe (pts=50000).
    demuxer
        .seek(
            StreamId(1),
            Timestamp::new(600, TimeBase::MILLIS),
            SeekMode::KeyframeBefore,
        )
        .unwrap();
    let p2 = demuxer.next_packet().unwrap();
    assert_eq!(p2.data, b"F2K00");
    let p3 = demuxer.next_packet().unwrap();
    assert_eq!(p3.data, b"F2N1");
    assert!(matches!(
        demuxer.next_packet(),
        Err(MediaError::EndOfStream)
    ));
}
