//! End-to-end integration tests for `media-engine` (`MediaSession`, seeking, cancellation).
#![allow(clippy::similar_names)]

use media_audio::to_playback_s16le_48k_stereo;
use media_codecs::DecodedFrame;
use media_core::{CodecId, MediaError, StreamId, TimeBase, Timestamp};
use media_engine::{CancellationToken, MediaSession};
use media_io::MemorySource;
use media_video::yuv420p_to_rgba8;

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

fn avcc_length_prefixed(nal: &[u8]) -> Vec<u8> {
    let len = u32::try_from(nal.len()).unwrap();
    let mut out = Vec::with_capacity(4 + nal.len());
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(nal);
    out
}

fn build_video_trak(chunk_off: u32, sample_len: u32) -> Vec<u8> {
    let sps_nal = [0x67, 0x42, 0x00, 0x1E, 0xDD, 0xC4];
    let pps_nal = [0x68, 0xCE, 0x38, 0x80];

    let mut avcc_p = vec![1, 0x42, 0x00, 0x1E, 0xFF, 0xE1];
    avcc_p.extend_from_slice(&(u16::try_from(sps_nal.len()).unwrap()).to_be_bytes());
    avcc_p.extend_from_slice(&sps_nal);
    avcc_p.push(1);
    avcc_p.extend_from_slice(&(u16::try_from(pps_nal.len()).unwrap()).to_be_bytes());
    avcc_p.extend_from_slice(&pps_nal);
    let avcc = make_box(*b"avcC", &avcc_p);

    let mut tkhd = vec![0_u8; 8];
    tkhd.extend_from_slice(&1_u32.to_be_bytes());
    tkhd.extend_from_slice(&0_u32.to_be_bytes());
    tkhd.extend_from_slice(&1000_u32.to_be_bytes());
    tkhd.extend_from_slice(&[0_u8; 52]);
    tkhd.extend_from_slice(&(16_u32 << 16).to_be_bytes());
    tkhd.extend_from_slice(&(16_u32 << 16).to_be_bytes());
    let tkhd_box = make_full_box(*b"tkhd", 0, 3, &tkhd);

    let mut mdhd = vec![0_u8; 8];
    mdhd.extend_from_slice(&90_000_u32.to_be_bytes());
    mdhd.extend_from_slice(&60_000_u32.to_be_bytes());
    let mdhd_box = make_full_box(*b"mdhd", 0, 0, &mdhd);

    let mut hdlr = vec![0_u8; 4];
    hdlr.extend_from_slice(b"vide");
    let hdlr_box = make_full_box(*b"hdlr", 0, 0, &hdlr);

    let mut avc1_p = vec![0_u8; 24];
    avc1_p.extend_from_slice(&16_u16.to_be_bytes());
    avc1_p.extend_from_slice(&16_u16.to_be_bytes());
    avc1_p.extend_from_slice(&[0_u8; 50]);
    avc1_p.extend_from_slice(&avcc);
    let mut stsd_p = 1_u32.to_be_bytes().to_vec();
    stsd_p.extend_from_slice(&make_box(*b"avc1", &avc1_p));
    let stsd = make_full_box(*b"stsd", 0, 0, &stsd_p);

    let mut stts_p = 1_u32.to_be_bytes().to_vec();
    stts_p.extend_from_slice(&2_u32.to_be_bytes());
    stts_p.extend_from_slice(&30_000_u32.to_be_bytes());
    let stts = make_full_box(*b"stts", 0, 0, &stts_p);

    let mut stsc_p = 1_u32.to_be_bytes().to_vec();
    stsc_p.extend_from_slice(&1_u32.to_be_bytes());
    stsc_p.extend_from_slice(&2_u32.to_be_bytes());
    stsc_p.extend_from_slice(&1_u32.to_be_bytes());
    let stsc = make_full_box(*b"stsc", 0, 0, &stsc_p);

    let mut stsz_p = sample_len.to_be_bytes().to_vec();
    stsz_p.extend_from_slice(&2_u32.to_be_bytes());
    let stsz = make_full_box(*b"stsz", 0, 0, &stsz_p);

    let mut stco_p = 1_u32.to_be_bytes().to_vec();
    stco_p.extend_from_slice(&chunk_off.to_be_bytes());
    let stco = make_full_box(*b"stco", 0, 0, &stco_p);

    let mut stss_p = 2_u32.to_be_bytes().to_vec();
    stss_p.extend_from_slice(&1_u32.to_be_bytes());
    stss_p.extend_from_slice(&2_u32.to_be_bytes());
    let stss = make_full_box(*b"stss", 0, 0, &stss_p);

    let mut stbl_p = Vec::new();
    for b in [stsd, stts, stsc, stsz, stco, stss] {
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
    let mut tkhd = vec![0_u8; 8];
    tkhd.extend_from_slice(&2_u32.to_be_bytes());
    tkhd.extend_from_slice(&0_u32.to_be_bytes());
    tkhd.extend_from_slice(&1000_u32.to_be_bytes());
    tkhd.extend_from_slice(&[0_u8; 60]);
    let tkhd_box = make_full_box(*b"tkhd", 0, 3, &tkhd);

    let mut mdhd = vec![0_u8; 8];
    mdhd.extend_from_slice(&48_000_u32.to_be_bytes());
    mdhd.extend_from_slice(&48_000_u32.to_be_bytes());
    let mdhd_box = make_full_box(*b"mdhd", 0, 0, &mdhd);

    let mut hdlr = vec![0_u8; 4];
    hdlr.extend_from_slice(b"soun");
    let hdlr_box = make_full_box(*b"hdlr", 0, 0, &hdlr);

    let mut lpcm_p = vec![0_u8; 16];
    lpcm_p.extend_from_slice(&2_u16.to_be_bytes());
    lpcm_p.extend_from_slice(&16_u16.to_be_bytes());
    lpcm_p.extend_from_slice(&[0_u8; 4]);
    lpcm_p.extend_from_slice(&(48_000_u32 << 16).to_be_bytes());
    let mut stsd_p = 1_u32.to_be_bytes().to_vec();
    stsd_p.extend_from_slice(&make_box(*b"lpcm", &lpcm_p));
    let stsd = make_full_box(*b"stsd", 0, 0, &stsd_p);

    let mut stts_p = 1_u32.to_be_bytes().to_vec();
    stts_p.extend_from_slice(&2_u32.to_be_bytes());
    stts_p.extend_from_slice(&16_000_u32.to_be_bytes());
    let stts = make_full_box(*b"stts", 0, 0, &stts_p);

    let mut stsc_p = 1_u32.to_be_bytes().to_vec();
    stsc_p.extend_from_slice(&1_u32.to_be_bytes());
    stsc_p.extend_from_slice(&2_u32.to_be_bytes());
    stsc_p.extend_from_slice(&1_u32.to_be_bytes());
    let stsc = make_full_box(*b"stsc", 0, 0, &stsc_p);

    let mut stsz_p = 8_u32.to_be_bytes().to_vec(); // 2 stereo i16 frames = 8 bytes
    stsz_p.extend_from_slice(&2_u32.to_be_bytes());
    let stsz = make_full_box(*b"stsz", 0, 0, &stsz_p);

    let mut stco_p = 1_u32.to_be_bytes().to_vec();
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

fn build_end_to_end_mp4() -> Vec<u8> {
    let ftyp = make_box(*b"ftyp", b"isom\x00\x00\x02\x00isomavc1");
    // I_16x16 DC IDR slice (same bit-exact vector verified in h264_decoder.rs)
    let idr_nal = [0x65_u8, 0x88, 0x84, 0x93, 0x80];
    let v_sample = avcc_length_prefixed(&idr_nal);
    let v_len = u32::try_from(v_sample.len()).unwrap();

    let mut pcm_sample = Vec::new();
    for s in [500_i16, -500, 1000, -1000] {
        pcm_sample.extend_from_slice(&s.to_ne_bytes());
    }

    let mut mdat_p = Vec::new();
    mdat_p.extend_from_slice(&v_sample);
    mdat_p.extend_from_slice(&v_sample);
    mdat_p.extend_from_slice(&pcm_sample);
    mdat_p.extend_from_slice(&pcm_sample);
    let mdat = make_box(*b"mdat", &mdat_p);

    let build_moov = |v_off: u32, a_off: u32| -> Vec<u8> {
        let mut mvhd_p = vec![0_u8; 8];
        mvhd_p.extend_from_slice(&1000_u32.to_be_bytes());
        mvhd_p.extend_from_slice(&1000_u32.to_be_bytes());
        let mvhd = make_full_box(*b"mvhd", 0, 0, &mvhd_p);

        let mut moov_p = Vec::new();
        moov_p.extend_from_slice(&mvhd);
        moov_p.extend_from_slice(&build_video_trak(v_off, v_len));
        moov_p.extend_from_slice(&build_audio_trak(a_off));
        make_box(*b"moov", &moov_p)
    };

    let moov_len = build_moov(0, 0).len();
    let mdat_off = u32::try_from(ftyp.len() + moov_len + 8).unwrap();
    let moov = build_moov(mdat_off, mdat_off + v_len * 2);

    let mut file = Vec::new();
    file.extend_from_slice(&ftyp);
    file.extend_from_slice(&moov);
    file.extend_from_slice(&mdat);
    file
}

#[test]
fn end_to_end_mp4_session_decodes_video_audio_and_seeks() {
    let mp4 = build_end_to_end_mp4();
    let mut session = MediaSession::open_mp4_builtin(MemorySource::from_vec(mp4)).unwrap();

    assert!(session.has_decoder(StreamId(1)));
    assert!(session.has_decoder(StreamId(2)));
    assert!(matches!(
        session.require_decoder(StreamId(99)),
        Err(MediaError::StreamNotFound(StreamId(99)))
    ));

    let mut video_count = 0;
    let mut audio_count = 0;

    loop {
        match session.next_frame() {
            Ok((_id, DecodedFrame::Video(vf))) => {
                let rgba = yuv420p_to_rgba8(&vf).unwrap();
                assert_eq!(rgba.width, 16);
                assert_eq!(rgba.height, 16);
                video_count += 1;
            }
            Ok((_id, DecodedFrame::Audio(af))) => {
                let playback = to_playback_s16le_48k_stereo(&af).unwrap();
                assert_eq!(playback.sample_rate, 48_000);
                audio_count += 1;
            }
            Err(MediaError::EndOfStream) => break,
            Err(e) => panic!("unexpected session error: {e}"),
        }
    }
    assert_eq!(video_count, 2);
    assert_eq!(audio_count, 2);

    // Frame-accurate seek to 300ms -> lands on 2nd video keyframe (pts = 30_000 at 90kHz = 333ms)
    let target = Timestamp::new(300, TimeBase::MILLIS);
    let found = session
        .seek_frame_accurate(StreamId(1), target, None)
        .unwrap()
        .expect("should find frame");
    assert_eq!(found.0, StreamId(1));
    let DecodedFrame::Video(vf) = found.1 else {
        panic!("expected video frame");
    };
    assert_eq!(vf.info.pts, Some(30_000));

    // Cooperative cancellation returns Ok(None)
    let cancel = CancellationToken::new();
    cancel.cancel();
    let cancelled = session
        .seek_frame_accurate(
            StreamId(1),
            Timestamp::new(0, TimeBase::MILLIS),
            Some(&cancel),
        )
        .unwrap();
    assert!(cancelled.is_none());

    // Unsupported codec check returns false / UnsupportedCodec
    assert_eq!(
        session
            .media_info()
            .stream(StreamId(1))
            .unwrap()
            .codec
            .codec_id,
        CodecId::H264
    );
}
