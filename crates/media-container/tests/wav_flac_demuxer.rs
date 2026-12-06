//! Integration tests for WAV and native FLAC demuxers.

use media_container::{
    Demuxer, ProbeConfidence, SeekMode, WavDemuxer, open_demuxer, probe_container,
};
use media_core::{CodecId, MediaError, Timestamp};
use media_io::MemorySource;

fn build_test_wav(sample_rate: u32, channels: u16, samples: &[i16]) -> Vec<u8> {
    let data_bytes = u32::try_from(samples.len() * 2).unwrap_or(u32::MAX);
    let riff_size = 36 + data_bytes;
    let byte_rate = sample_rate * u32::from(channels) * 2;
    let block_align = channels * 2;

    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes()); // PCM
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&16_u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

#[test]
fn wav_demuxer_probes_reads_and_seeks() {
    let samples: Vec<i16> = (0..10_000).map(|i| (i % 1000) as i16).collect();
    let wav = build_test_wav(48_000, 2, &samples);

    let probed = probe_container(&wav[..16]);
    assert_eq!(probed.format_name, "wav");
    assert_eq!(probed.confidence, ProbeConfidence::High);

    let mut demux = open_demuxer(MemorySource::from_vec(wav)).expect("open wav");
    assert_eq!(demux.format_name(), "wav");
    let (sid, tb) = {
        let stream = &demux.media_info().streams[0];
        assert_eq!(stream.codec.codec_id, CodecId::Pcm);
        (stream.id, stream.time_base)
    };

    let mut total_bytes = 0_usize;
    loop {
        match demux.next_packet() {
            Ok(pkt) => total_bytes += pkt.data.len(),
            Err(MediaError::EndOfStream) => break,
            Err(err) => panic!("unexpected err: {err}"),
        }
    }
    assert_eq!(total_bytes, samples.len() * 2);

    demux
        .seek(sid, Timestamp::new(1000, tb), SeekMode::KeyframeBefore)
        .expect("seek");
    let pkt = demux.next_packet().expect("pkt after seek");
    assert_eq!(pkt.pts, Some(1000));
    let _ = WavDemuxer::open(MemorySource::from_vec(build_test_wav(
        44_100,
        1,
        &[1, 2, 3, 4],
    )))
    .unwrap();
}

#[test]
fn wav_muxer_roundtrips_with_wav_demuxer() {
    use std::io::Cursor;

    use media_container::{Muxer, WavMuxer};
    use media_core::{
        AudioParameters, CodecParameters, MediaType, Metadata, Packet, Stream, StreamId, TimeBase,
    };

    let mut codec = CodecParameters::new(CodecId::Pcm);
    codec.audio = Some(AudioParameters {
        sample_rate: 48_000,
        channels: 2,
    });
    codec.extra_data = vec![1]; // S16LE

    let stream = Stream {
        id: StreamId(1),
        index: 0,
        media_type: MediaType::Audio,
        codec,
        time_base: TimeBase::new(1, 48_000).unwrap(),
        duration: None,
        start_time: Some(0),
        metadata: Metadata::default(),
    };

    let mut cursor = Cursor::new(Vec::new());
    let mut muxer = WavMuxer::new(&mut cursor);
    let sid = muxer.add_stream(&stream).expect("add stream");
    muxer.write_header().expect("write header");

    let mut pcm_bytes = Vec::new();
    for i in 0..480_i16 {
        pcm_bytes.extend_from_slice(&i.to_le_bytes());
        pcm_bytes.extend_from_slice(&(-i).to_le_bytes());
    }
    let pkt = Packet::new(sid, pcm_bytes.clone(), stream.time_base);
    muxer.write_packet(&pkt).expect("write packet");
    muxer.finalize().expect("finalize");

    let wav_bytes = cursor.into_inner();
    assert_eq!(probe_container(&wav_bytes[..12]).format_name, "wav");

    let mut demux = open_demuxer(MemorySource::from_vec(wav_bytes)).expect("open muxed wav");
    let info = demux.media_info();
    assert_eq!(info.streams[0].codec.codec_id, CodecId::Pcm);
    let audio = info.streams[0].codec.audio.as_ref().unwrap();
    assert_eq!(audio.sample_rate, 48_000);
    assert_eq!(audio.channels, 2);

    let out_pkt = demux.next_packet().expect("read muxed packet");
    assert_eq!(out_pkt.data, pcm_bytes);
}
