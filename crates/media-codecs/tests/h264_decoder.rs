//! Integration tests for H.264 transforms, intra prediction, CAVLC, and `H264Decoder`.

use media_codecs::h264::{
    DecodedPictureBuffer, Intra4x4Mode, Intra4x4Neighbors, Intra8x8Neighbors, Intra16x16Mode,
    Intra16x16Neighbors, IntraChromaMode, ZIGZAG_8X8, deblock_frame, decode_cavlc_block,
    dequant_4x4, dequant_4x4_scaled, dequant_8x8, dequant_8x8_scaled, dequant_chroma_dc_scaled,
    dequant_luma_dc_scaled, hadamard_2x2, hadamard_4x4, idct_4x4, idct_8x8, mc_chroma_block,
    mc_luma_block, predict_intra_4x4, predict_intra_8x8, predict_intra_8x8_chroma,
    predict_intra_16x16, register_builtin_decoders,
};
use media_codecs::{CodecRegistry, DecodedFrame};
use media_core::{CodecId, CodecParameters, FrameInfo, MediaError, Packet, StreamId, TimeBase};
use media_io::BitReader;
use media_video::{PixelFormat, VideoFrame, yuv420p_to_rgba8};

#[test]
fn h264_transforms_and_dequant() {
    // Constant DC block: all-equal spatial residual after idct_4x4
    let mut block = [0_i32; 16];
    block[0] = 64;
    let mut out = [0_i32; 16];
    idct_4x4(&block, &mut out);
    assert!(out.iter().all(|&v| v == 1));

    // Dequantization at QP=0 (scale=10 at (0,0), skip_dc=false)
    let mut q = [1_i32; 16];
    dequant_4x4(&mut q, 0, true);
    assert_eq!(q[0], 1); // DC skipped
    assert_eq!(q[1], 13); // mixed (0,1) at QP%6 == 0 -> 13
    assert_eq!(q[5], 16); // odd/odd (1,1) at QP%6 == 0 -> 16

    // 2x2 and 4x4 Hadamard
    assert_eq!(hadamard_2x2(&[1, 1, 1, 1]), [4, 0, 0, 0]);
    let mut dc16 = [0_i32; 16];
    dc16[0] = 1;
    assert_eq!(hadamard_4x4(&dc16), [1_i32; 16]);
}

#[test]
fn intra_prediction_modes() {
    let top16 = [10_u8; 16];
    let left16 = [20_u8; 16];
    let mut out16 = [0_u8; 256];
    predict_intra_16x16(
        Intra16x16Mode::Dc,
        &Intra16x16Neighbors {
            top: Some(&top16),
            left: Some(&left16),
            top_left: Some(15),
        },
        &mut out16,
    );
    assert!(out16.iter().all(|&v| v == 15));

    let mut out4 = [0_u8; 16];
    predict_intra_4x4(
        Intra4x4Mode::Vertical,
        &Intra4x4Neighbors {
            top: Some(&[1, 2, 3, 4]),
            top_right: None,
            left: None,
            top_left: None,
        },
        &mut out4,
    );
    assert_eq!(&out4[0..4], &[1, 2, 3, 4]);
    assert_eq!(&out4[12..16], &[1, 2, 3, 4]);

    let mut out_c = [0_u8; 64];
    predict_intra_8x8_chroma(
        IntraChromaMode::Horizontal,
        None,
        Some(&[42; 8]),
        &mut out_c,
    );
    assert!(out_c.iter().all(|&v| v == 42));
}

#[test]
fn high_profile_8x8_transforms_and_intra() {
    assert_eq!(ZIGZAG_8X8[0], 0);
    assert_eq!(ZIGZAG_8X8[63], 63);
    let mut seen = [false; 64];
    for &idx in &ZIGZAG_8X8 {
        seen[idx] = true;
    }
    assert!(seen.iter().all(|&v| v));

    let mut q0 = [0i32; 64];
    q0[0] = 1;
    dequant_8x8(&mut q0, 0);
    assert_eq!(q0[0], 5);

    let mut q36 = [0i32; 64];
    q36[0] = 1;
    dequant_8x8(&mut q36, 36);
    assert_eq!(q36[0], 320);

    let mut dc_in = [0i32; 64];
    dc_in[0] = 32;
    let mut idct_out = [0i32; 64];
    idct_8x8(&dc_in, &mut idct_out);
    assert!(idct_out.iter().all(|&v| v == 1));

    let mut out = [0u8; 64];
    let dc_none = Intra8x8Neighbors {
        top: None,
        top_right: None,
        left: None,
        top_left: None,
    };
    predict_intra_8x8(Intra4x4Mode::Dc, &dc_none, &mut out);
    assert!(out.iter().all(|&v| v == 128));

    let top_100 = [100u8; 8];
    let nbr_v = Intra8x8Neighbors {
        top: Some(&top_100),
        top_right: None,
        left: None,
        top_left: Some(100),
    };
    predict_intra_8x8(Intra4x4Mode::Vertical, &nbr_v, &mut out);
    assert!(out.iter().all(|&v| v == 100));

    let left_40 = [40u8; 8];
    let nbr_h = Intra8x8Neighbors {
        top: None,
        top_right: None,
        left: Some(&left_40),
        top_left: Some(40),
    };
    predict_intra_8x8(Intra4x4Mode::Horizontal, &nbr_h, &mut out);
    assert!(out.iter().all(|&v| v == 40));

    let top_20 = [20u8; 8];
    let tr_60 = [60u8; 8];
    let nbr_ddl = Intra8x8Neighbors {
        top: Some(&top_20),
        top_right: Some(&tr_60),
        left: None,
        top_left: Some(20),
    };
    predict_intra_8x8(Intra4x4Mode::DiagonalDownLeft, &nbr_ddl, &mut out);
    assert_eq!(out[0], 20);
    assert_eq!(out[63], 60);
}

#[test]
fn scaling_lists_dequant_and_dc_scaling() {
    let flat_4 = [16_u8; 16];
    let flat_8 = [16_u8; 64];
    for qp in [0_u8, 18, 24, 36, 51] {
        let mut coeffs = [0_i32; 16];
        for (i, slot) in coeffs.iter_mut().enumerate() {
            let v = i32::try_from(i).unwrap();
            *slot = if i % 2 == 0 { v + 1 } else { -v };
        }
        let mut expected = coeffs;
        let mut actual = coeffs;
        dequant_4x4(&mut expected, qp, false);
        dequant_4x4_scaled(&mut actual, qp, false, &flat_4);
        assert_eq!(actual, expected);

        let mut c8 = [0_i32; 64];
        for (i, slot) in c8.iter_mut().enumerate() {
            *slot = (i32::try_from(i).unwrap() % 7) - 3;
        }
        let mut exp8 = c8;
        let mut act8 = c8;
        dequant_8x8(&mut exp8, qp);
        dequant_8x8_scaled(&mut act8, qp, &flat_8);
        assert_eq!(act8, exp8);
    }

    let double_4 = [32_u8; 16];
    let mut c4_a = [1_i32; 16];
    let mut c4_b = [1_i32; 16];
    dequant_4x4_scaled(&mut c4_a, 24, false, &flat_4);
    dequant_4x4_scaled(&mut c4_b, 24, false, &double_4);
    assert_eq!(c4_a[0], 160);
    assert_eq!(c4_b[0], 320);

    let double_8 = [32_u8; 64];
    let mut c8_b = [1_i32; 64];
    dequant_8x8_scaled(&mut c8_b, 36, &double_8);
    assert_eq!(c8_b[0], 640);

    let mut luma_dc_36 = [1_i32; 16];
    dequant_luma_dc_scaled(&mut luma_dc_36, 36, 16);
    assert_eq!(luma_dc_36[0], 160);

    let mut luma_dc_24 = [1_i32; 16];
    dequant_luma_dc_scaled(&mut luma_dc_24, 24, 16);
    assert_eq!(luma_dc_24[0], 40);

    let mut chroma_dc_0 = [2_i32; 4];
    dequant_chroma_dc_scaled(&mut chroma_dc_0, 0, 16);
    assert_eq!(chroma_dc_0[0], 10);
}

#[test]
fn cavlc_zero_block_and_single_trailing_one() {
    // nC = 0: '1' -> TotalCoeff=0
    let mut br = BitReader::new(&[0b1000_0000]);
    let mut coeffs = [99_i32; 16];
    let tc = decode_cavlc_block(&mut br, &mut coeffs, 16, 0).unwrap();
    assert_eq!(tc, 0);
    assert_eq!(coeffs, [0_i32; 16]);

    // nC = 0: '01' (tc=1, t1=1), sign=0 (+1), total_zeros='1' (0 zeros) -> coeff[0] = +1
    let mut br2 = BitReader::new(&[0b0101_0000]);
    let tc2 = decode_cavlc_block(&mut br2, &mut coeffs, 16, 0).unwrap();
    assert_eq!(tc2, 1);
    assert_eq!(coeffs[0], 1);
}

#[test]
fn h264_decoder_decodes_ipcm_idr_frame_end_to_end() {
    let mut registry = CodecRegistry::new();
    register_builtin_decoders(&mut registry);
    assert!(registry.supports_decoder(&CodecId::H264));

    let params = CodecParameters::new(CodecId::H264);
    let mut decoder = registry.create_decoder(&params).unwrap();

    // Minimal 16x16 Baseline SPS (profile=66, level=30, 1x1 MB, no crop, frame_mbs_only=1)
    // Bytes: 67 42 00 1E | 8D 8D 40 50 1E D0 0F 08 84 6A (standard 16x16 Baseline SPS)
    // Let's build exact bit-packed SPS & PPS & CAVLC I_PCM IDR slice!
    // SPS RBSP: profile=66(8), flags=0(8), level=30(8), id=0(1:'1'), log2_max_fn=0(1:'1'),
    // poc_type=2(3:'011'), max_ref=0(1:'1'), gaps=0(1), w_mbs=0(1:'1'), h_mbs=0(1:'1'),
    // frame_mbs_only=1(1), direct_8x8=0(1), crop=0(1), vui=0(1)
    // Bits: 01000010 00000000 00011110 | 1 1 011 1 0 1 1 1 0 0 0 | pad: 100
    // Byte 3: 1101_1101 = 0xDD; Byte 4: 1100_0100 = 0xC4
    let sps_nal = [0x67, 0x42, 0x00, 0x1E, 0xDD, 0xC4];

    // PPS RBSP: id=0(1), sps_id=0(1), cabac=0(1), pic_order=0(1), slice_groups=0(1),
    // l0=0(1), l1=0(1), wp=0(1), wbp=00(2), qp=0(1), qs=0(1), cqp=0(1), dbf=0(1), cip=0(1), rpic=0(1)
    // 16 bits: 1100_1110 0011_1000 = 0xCE, 0x38 (+ rbsp_trailing 0x80)
    let pps_nal = [0x68, 0xCE, 0x38, 0x80];

    // IDR Slice RBSP (CAVLC, I_PCM mb_type=25):
    // first_mb=0(1:'1'), slice_type=7(7:'0001000'), pps_id=0(1:'1'), frame_num=0(4:'0000'),
    // idr_pic_id=0(1:'1'), no_output=0(1:'0'), long_term=0(1:'0'), slice_qp_delta=0(1:'1'),
    // mb_type=25(9:'000011010'), align(000000) -> 0x88, 0x84, 0x86, 0x80
    let mut idr_nal = vec![0x65, 0x88, 0x84, 0x86, 0x80];
    idr_nal.extend(std::iter::repeat_n(235_u8, 256)); // Y = 235 (limited white)
    idr_nal.extend(std::iter::repeat_n(128_u8, 128)); // U = 128, V = 128

    let mut annex_b = Vec::new();
    for nal in [&sps_nal[..], &pps_nal[..], &idr_nal[..]] {
        annex_b.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
        annex_b.extend_from_slice(nal);
    }

    let pkt = Packet::new(StreamId(1), annex_b, TimeBase::MPEG_TS);
    decoder.send_packet(&pkt).unwrap();

    let DecodedFrame::Video(frame) = decoder.receive_frame().unwrap() else {
        panic!("expected video frame");
    };
    assert_eq!(frame.width, 16);
    assert_eq!(frame.height, 16);
    assert_eq!(frame.format, PixelFormat::Yuv420p);

    let rgba = yuv420p_to_rgba8(&frame).unwrap();
    assert_eq!(
        &rgba.buffer.plane(0).unwrap().row(0).unwrap()[0..4],
        &[255, 255, 255, 255]
    );

    decoder.flush().unwrap();
    assert!(matches!(
        decoder.receive_frame(),
        Err(MediaError::EndOfStream)
    ));
}

#[test]
fn h264_decoder_decodes_cavlc_i16x16_and_i4x4_frames() {
    let mut registry = CodecRegistry::new();
    register_builtin_decoders(&mut registry);

    let sps_nal = [0x67, 0x42, 0x00, 0x1E, 0xDD, 0xC4];
    let pps_nal = [0x68, 0xCE, 0x38, 0x80];

    // 1) I_16x16 DC (mb_type=3 -> '00100'), chroma=DC('1'), qp_delta=0('1'), dc_coeff_token=0('1')
    // Header prefix (17 bits): 1000_1000, 1000_0100, 1... -> + 00100 + 1 + 1 + 1 = 25 bits
    // Byte 2: 1 00100 1 1 = 0x93; Byte 3: 1 0000000 = 0x80
    let mut stream_16x16 = Vec::new();
    for nal in [
        &sps_nal[..],
        &pps_nal[..],
        &[0x65, 0x88, 0x84, 0x93, 0x80][..],
    ] {
        stream_16x16.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
        stream_16x16.extend_from_slice(nal);
    }

    let mut dec = registry
        .create_decoder(&CodecParameters::new(CodecId::H264))
        .unwrap();
    dec.send_packet(&Packet::new(StreamId(1), stream_16x16, TimeBase::MPEG_TS))
        .unwrap();
    let DecodedFrame::Video(f16) = dec.receive_frame().unwrap() else {
        panic!("expected video frame");
    };
    assert!(
        f16.buffer
            .plane(0)
            .unwrap()
            .data()
            .iter()
            .all(|&p| p == 128)
    );
    assert!(
        f16.buffer
            .plane(1)
            .unwrap()
            .data()
            .iter()
            .all(|&p| p == 128)
    );

    // 2) I_4x4 (mb_type=0 -> '1'), 16x prev_intra4x4_pred_mode=1 ('1'x16), chroma=DC('1'), cbp=0('00100' -> idx 3 in INTRA_4X4_CBP_MAP)
    // Header prefix (17 bits): 1000_1000, 1000_0100, 1 | mb_type(1) | 16x(1) | chroma(1) | cbp=3(00100)
    // 17 + 1 + 16 + 1 + 5 = 40 bits (5 bytes exact!):
    // Byte 2: 1 1 111111 = 0xFF
    // Byte 3: 11111111 = 0xFF
    // Byte 4: 11 1 00100 = 0xE4
    let mut stream_4x4 = Vec::new();
    for nal in [
        &sps_nal[..],
        &pps_nal[..],
        &[0x65, 0x88, 0x84, 0xFF, 0xFF, 0xE4][..],
    ] {
        stream_4x4.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
        stream_4x4.extend_from_slice(nal);
    }
    dec.reset();
    dec.send_packet(&Packet::new(StreamId(1), stream_4x4, TimeBase::MPEG_TS))
        .unwrap();
    let DecodedFrame::Video(f4) = dec.receive_frame().unwrap() else {
        panic!("expected video frame");
    };
    assert!(f4.buffer.plane(0).unwrap().data().iter().all(|&p| p == 128));
}

#[test]
fn dpb_deblock_inter_and_pslice_decode() {
    // 1. DPB sliding window
    let mut dpb = DecodedPictureBuffer::new(2);
    let info = FrameInfo::new(TimeBase::MPEG_TS);
    let f1 = VideoFrame::allocate(16, 16, PixelFormat::Yuv420p, info).unwrap();
    let f2 = VideoFrame::allocate(16, 16, PixelFormat::Yuv420p, info).unwrap();
    let f3 = VideoFrame::allocate(16, 16, PixelFormat::Yuv420p, info).unwrap();
    dpb.push_reference(f1, 0, 0);
    dpb.push_reference(f2, 1, 2);
    dpb.push_reference(f3, 2, 4);
    assert_eq!(dpb.len(), 2);
    assert_eq!(dpb.get_ref_l0(0).unwrap().frame_num, 2);
    assert_eq!(dpb.get_ref_l0(1).unwrap().frame_num, 1);

    // 2. Deblocking smooths a step edge across 16x16 MB boundary
    let mut blk = VideoFrame::allocate(32, 16, PixelFormat::Yuv420p, info).unwrap();
    let stride = blk.buffer.plane(0).unwrap().stride();
    let data = blk.buffer.planes_mut()[0].data_mut();
    for r in 0..16 {
        data[r * stride..r * stride + 16].fill(100);
        data[r * stride + 16..r * stride + 32].fill(112);
    }
    deblock_frame(&mut blk, 2, 1, &[26, 26], &[true, true]);
    let after = blk.buffer.plane(0).unwrap().row(0).unwrap();
    assert!(after[15] > 100 && after[16] < 112);

    // 3. Motion compensation (half-pel and chroma)
    let mut ref_mc = VideoFrame::allocate(16, 16, PixelFormat::Yuv420p, info).unwrap();
    ref_mc.buffer.planes_mut()[0].data_mut().fill(64);
    ref_mc.buffer.planes_mut()[1].data_mut().fill(96);
    let mut mc_y = [0_u8; 16];
    mc_luma_block(&ref_mc, 0, 0, 4, 4, 2, 2, &mut mc_y);
    assert!(mc_y.iter().all(|&v| v == 64));
    let mut mc_u = [0_u8; 16];
    mc_chroma_block(&ref_mc, 1, 0, 0, 4, 4, 4, 4, &mut mc_u);
    assert!(mc_u.iter().all(|&v| v == 96));

    // 4. Multi-frame IDR I_16x16 (pts=0) followed by P_Skip non-IDR slice (pts=30000)
    let mut registry = CodecRegistry::new();
    register_builtin_decoders(&mut registry);
    let mut dec = registry
        .create_decoder(&CodecParameters::new(CodecId::H264))
        .unwrap();

    let sps_nal = [0x67, 0x42, 0x00, 0x1E, 0xDD, 0xC4];
    let pps_nal = [0x68, 0xCE, 0x38, 0x80];
    let idr_nal = [0x65, 0x88, 0x84, 0x93, 0x80];

    // P-slice (nal_unit_type=1, nal_ref_idc=2 -> 0x41):
    // first_mb=0(1:'1'), slice_type=0(1:'1'), pps_id=0(1:'1'), frame_num=1(4:'0001'),
    // num_ref_idx_override=0(1:'0') -> 0xE2
    // ref_pic_mod_l0=0(1:'0'), adaptive_marking=0(1:'0'), slice_qp_delta=0(1:'1'), mb_skip_run=1(3:'010') -> 0x28
    let p_nal = [0x41, 0xE2, 0x28];

    let mut idr_pkt_data = Vec::new();
    for nal in [&sps_nal[..], &pps_nal[..], &idr_nal[..]] {
        idr_pkt_data.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
        idr_pkt_data.extend_from_slice(nal);
    }
    let mut p_pkt_data = vec![0x00, 0x00, 0x00, 0x01];
    p_pkt_data.extend_from_slice(&p_nal);

    let mut pkt1 = Packet::new(StreamId(1), idr_pkt_data, TimeBase::MPEG_TS);
    pkt1.pts = Some(0);
    dec.send_packet(&pkt1).unwrap();
    let DecodedFrame::Video(vf1) = dec.receive_frame().unwrap() else {
        panic!("expected IDR video frame");
    };
    assert!(vf1.info.is_keyframe);

    let mut pkt2 = Packet::new(StreamId(1), p_pkt_data, TimeBase::MPEG_TS);
    pkt2.pts = Some(30_000);
    dec.send_packet(&pkt2).unwrap();
    let DecodedFrame::Video(vf2) = dec.receive_frame().unwrap() else {
        panic!("expected P-slice video frame");
    };
    assert!(!vf2.info.is_keyframe);
    assert_eq!(vf2.info.pts, Some(30_000));
    assert!(
        vf2.buffer
            .plane(0)
            .unwrap()
            .data()
            .iter()
            .all(|&p| p == 128)
    );
}

#[test]
fn dpb_mmco_marks_short_term_unused_and_resets() {
    use media_codecs::h264::dpb::DecodedPictureBuffer;
    use media_codecs::h264::slice::MmcoOp;
    use media_video::{PixelFormat, VideoFrame};

    let mut dpb = DecodedPictureBuffer::new(4);
    for (fn_val, poc) in [(0_u32, 0_i32), (1, 8), (2, 4), (3, 16)] {
        let vf = VideoFrame::allocate(
            16,
            16,
            PixelFormat::Yuv420p,
            FrameInfo::new(TimeBase::MPEG_TS),
        )
        .unwrap();
        dpb.push_reference(vf, fn_val, poc);
    }
    assert_eq!(dpb.len(), 4);

    // At frame_num=4, MMCO op=1 with difference_of_pic_nums_minus1=1 removes picNumX = 4 - 2 = 2.
    let evicted = dpb.apply_mmco(
        &[MmcoOp::MarkShortTermUnused {
            difference_of_pic_nums_minus1: 1,
        }],
        4,
        16,
    );
    assert_eq!(evicted.len(), 1);
    assert_eq!(dpb.len(), 3);
    assert!(dpb.get_ref_l0(0).is_some_and(|r| r.frame_num == 3));
    assert!(dpb.get_ref_l0(1).is_some_and(|r| r.frame_num == 1));
    assert!(dpb.get_ref_l0(2).is_some_and(|r| r.frame_num == 0));

    let reset_evicted = dpb.apply_mmco(&[MmcoOp::ResetAll], 5, 16);
    assert_eq!(reset_evicted.len(), 3);
    assert!(dpb.is_empty());
}
