//! Integration tests for H.264 NAL, AVCC, SPS, PPS, `SliceHeader`, and CABAC.

use media_codecs::h264::{
    AvccConfig, CabacDecoder, ContextModel, NalUnitHeader, NalUnitType, PictureParameterSet,
    SequenceParameterSet, SliceHeader, SliceType, remove_emulation_prevention_bytes,
    split_annex_b_nalus, split_avcc_nalus,
};
use media_core::MediaError;
use media_io::BitReader;

#[test]
fn rbsp_unescaping_and_annex_b_splitting() {
    let raw = [0x00, 0x00, 0x03, 0x01, 0xAA, 0x00, 0x00, 0x03, 0x00];
    assert_eq!(
        remove_emulation_prevention_bytes(&raw),
        vec![0x00, 0x00, 0x01, 0xAA, 0x00, 0x00, 0x00]
    );

    let stream = [
        0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1E, // SPS
        0x00, 0x00, 0x01, 0x68, 0xCE, 0x38, 0x80, // PPS
    ];
    let nalus = split_annex_b_nalus(&stream);
    assert_eq!(nalus.len(), 2);
    assert_eq!(
        NalUnitHeader::parse(nalus[0][0]).unwrap().unit_type,
        NalUnitType::Sps
    );
    assert_eq!(
        NalUnitHeader::parse(nalus[1][0]).unwrap().unit_type,
        NalUnitType::Pps
    );
}

#[test]
fn avcc_config_and_packet_splitting() {
    // Minimal 1920x1080 High Profile SPS (with cropping 1088 -> 1080) and PPS
    let sps_nal: Vec<u8> = vec![
        0x67, 0x64, 0x00, 0x28, 0xAC, 0xD9, 0x40, 0x78, 0x02, 0x27, 0xE5, 0xC0, 0x44, 0x00, 0x00,
        0x03, 0x00, 0x04, 0x00, 0x00, 0x03, 0x00, 0xF0, 0x3C, 0x60, 0xC6, 0x58,
    ];
    let pps_nal: Vec<u8> = vec![0x68, 0xEB, 0xE3, 0xCB, 0x22, 0xC0];

    let mut avcc_bytes = vec![1, 0x64, 0x00, 0x28, 0xFF, 0xE1];
    avcc_bytes.extend_from_slice(&(u16::try_from(sps_nal.len()).unwrap()).to_be_bytes());
    avcc_bytes.extend_from_slice(&sps_nal);
    avcc_bytes.push(1);
    avcc_bytes.extend_from_slice(&(u16::try_from(pps_nal.len()).unwrap()).to_be_bytes());
    avcc_bytes.extend_from_slice(&pps_nal);

    let avcc = AvccConfig::parse(&avcc_bytes).unwrap();
    assert_eq!(avcc.nal_length_size, 4);
    assert_eq!(avcc.sps.len(), 1);
    assert_eq!(avcc.pps.len(), 1);

    let sps = SequenceParameterSet::parse_rbsp(&avcc.sps[0][1..]).unwrap();
    assert_eq!(sps.profile_idc, 100);
    assert_eq!(sps.coded_width(), 1920);
    assert_eq!(sps.coded_height(), 1088);
    assert_eq!(sps.display_width(), 1920);
    assert_eq!(sps.display_height(), 1080);

    let pps = PictureParameterSet::parse_rbsp(&avcc.pps[0][1..]).unwrap();
    assert!(pps.cabac);
    assert_eq!(pps.sps_id, sps.id);

    // AVCC packet with 4-byte length prefix
    let mut pkt = Vec::new();
    pkt.extend_from_slice(&7_u32.to_be_bytes());
    pkt.extend_from_slice(&[0x65, 0x88, 0x84, 0x00, 0x00, 0x00, 0x00]);
    let split = split_avcc_nalus(&pkt, avcc.nal_length_size).unwrap();
    assert_eq!(split, vec![&[0x65, 0x88, 0x84, 0x00, 0x00, 0x00, 0x00][..]]);

    // SliceHeader parse on IDR slice RBSP
    let rbsp = remove_emulation_prevention_bytes(&split[0][1..]);
    let mut br = BitReader::new(&rbsp);
    let sh = SliceHeader::parse(&mut br, NalUnitType::SliceIdr, &sps, &pps).unwrap();
    assert_eq!(sh.first_mb_in_slice, 0);
    assert_eq!(sh.slice_type, SliceType::I);
    assert_eq!(sh.idr_pic_id, Some(0));
}

#[test]
fn cabac_context_init_and_arithmetic_decoding() {
    let mut ctx = ContextModel::init(15, 30, 26);
    assert!(ctx.state <= 63);
    assert!(ctx.mps <= 1);

    let mut cabac = CabacDecoder::new(&[0x00, 0x10, 0x80, 0xFF]).unwrap();
    let b0 = cabac.decode_decision(&mut ctx).unwrap();
    assert!(b0 <= 1);
    let bypass = cabac.decode_bypass().unwrap();
    assert!(bypass <= 1);
    let term = cabac.decode_terminate().unwrap();
    assert!(term <= 1);

    assert!(matches!(
        CabacDecoder::new(&[0x00]),
        Err(MediaError::UnexpectedEof)
    ));
}
