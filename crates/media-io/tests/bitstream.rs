//! Integration tests for `media-io` bitstream and Exp-Golomb parsing.

use media_core::MediaError;
use media_io::BitReader;

#[test]
fn read_bits_and_peek_across_byte_boundaries() {
    // 0b1011_0010, 0b0101_1101
    let data = [0b1011_0010, 0b0101_1101];
    let mut br = BitReader::new(&data);

    assert_eq!(br.bits_remaining(), 16);
    assert_eq!(br.bytes_remaining(), 2);
    assert!(br.is_byte_aligned());

    assert_eq!(br.peek_bits(4).unwrap(), 0b1011);
    assert_eq!(br.bit_position(), 0);

    assert_eq!(br.read_bits(3).unwrap(), 0b101);
    assert!(!br.is_byte_aligned());
    assert_eq!(br.read_bits(7).unwrap(), 0b100_1001);
    assert_eq!(br.bit_position(), 10);
    assert_eq!(br.read_bits(0).unwrap(), 0);
    assert_eq!(br.read_bits(6).unwrap(), 0b01_1101);
    assert_eq!(br.bits_remaining(), 0);
    assert!(br.is_byte_aligned());

    assert!(matches!(br.read_bit(), Err(MediaError::UnexpectedEof)));
}

#[test]
fn read_bits_u64_and_bounds_checks() {
    let data = [0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC, 0xDE, 0xF0];
    let mut br = BitReader::new(&data);

    assert!(matches!(br.read_bits(33), Err(MediaError::InvalidData(_))));
    assert!(matches!(
        br.read_bits_u64(65),
        Err(MediaError::InvalidData(_))
    ));

    let val = br.read_bits_u64(40).unwrap();
    assert_eq!(val, 0x12_3456_789A);
    assert_eq!(br.bits_remaining(), 24);
}

#[test]
fn align_and_read_aligned_bytes() {
    let data = [0b1010_0000, 0xAA, 0xBB, 0xCC];
    let mut br = BitReader::new(&data);

    assert!(br.read_bit().unwrap());
    assert!(!br.read_bit().unwrap());
    let slice = br.read_aligned_bytes(2).unwrap();
    assert_eq!(slice, &[0xAA, 0xBB]);
    assert_eq!(br.bytes_remaining(), 1);
    assert!(matches!(
        br.read_aligned_bytes(2),
        Err(MediaError::UnexpectedEof)
    ));
}

#[test]
fn exp_golomb_ue_and_se_vectors() {
    // Bitstream containing ue(v): 0 (1), 1 (010), 2 (011), 3 (00100), 4 (00101), 7 (0001000)
    // Bits: 1 | 010 | 011 | 00100 | 00101 | 0001000 | 00 (padding)
    // Bytes: 1010_0110, 0100_0010, 1000_1000, 0000_0000
    let ue_bytes = [0b1010_0110, 0b0100_0010, 0b1000_1000, 0b0000_0000];
    let mut br = BitReader::new(&ue_bytes);
    assert_eq!(br.read_ue().unwrap(), 0);
    assert_eq!(br.read_ue().unwrap(), 1);
    assert_eq!(br.read_ue().unwrap(), 2);
    assert_eq!(br.read_ue().unwrap(), 3);
    assert_eq!(br.read_ue().unwrap(), 4);
    assert_eq!(br.read_ue().unwrap(), 7);

    // Same bit patterns interpreted as se(v):
    // code_num: 0->0, 1->1, 2->-1, 3->2, 4->-2, 7->4
    let mut br_se = BitReader::new(&ue_bytes);
    assert_eq!(br_se.read_se().unwrap(), 0);
    assert_eq!(br_se.read_se().unwrap(), 1);
    assert_eq!(br_se.read_se().unwrap(), -1);
    assert_eq!(br_se.read_se().unwrap(), 2);
    assert_eq!(br_se.read_se().unwrap(), -2);
    assert_eq!(br_se.read_se().unwrap(), 4);
}

#[test]
fn exp_golomb_rejects_truncated_and_adversarial_codes() {
    // Truncated: all zeros
    let truncated = [0x00, 0x00];
    let mut br_trunc = BitReader::new(&truncated);
    assert!(matches!(br_trunc.read_ue(), Err(MediaError::UnexpectedEof)));

    // Adversarial: 32 leading zero bits (> 31 limit)
    let too_many_zeros = [0x00, 0x00, 0x00, 0x00, 0x80];
    let mut br_adv = BitReader::new(&too_many_zeros);
    assert!(matches!(br_adv.read_ue(), Err(MediaError::InvalidData(_))));

    // Boundary: 31 leading zeros + 31 '1' bits = (2^31 - 1) + (2^31 - 1) = u32::MAX - 1
    let max_31_prefix = [0x00, 0x00, 0x00, 0x01, 0xFF, 0xFF, 0xFF, 0xFE];
    let mut br_max = BitReader::new(&max_31_prefix);
    assert_eq!(br_max.read_ue().unwrap(), u32::MAX - 1);
}
