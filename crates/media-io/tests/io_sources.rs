//! Integration tests for `media-io`.

use std::io::Cursor;

use media_core::MediaError;
use media_io::{ByteReader, MediaSource, MemorySource, StreamSource};

#[test]
fn memory_source_read_seek_and_bounds() {
    let data = b"ftypisom\x00\x00\x02\x00".to_vec();
    let mut src = MemorySource::from_vec(data);

    assert!(src.is_seekable());
    assert_eq!(src.len(), Some(12));
    assert_eq!(src.position().unwrap(), 0);

    src.skip(4).unwrap();
    assert_eq!(src.position().unwrap(), 4);

    let mut fourcc = [0_u8; 4];
    std::io::Read::read_exact(&mut src, &mut fourcc).unwrap();
    assert_eq!(&fourcc, b"isom");

    src.seek_to(0).unwrap();
    assert_eq!(src.position().unwrap(), 0);

    let err = src.seek_to(100).unwrap_err();
    assert!(matches!(
        err,
        MediaError::SeekOutOfBounds {
            offset: 100,
            length: Some(12)
        }
    ));
}

#[test]
fn byte_reader_parses_be_and_rejects_unbounded_allocations() {
    let raw = [0x00, 0x00, 0x00, 0x18, b'f', b't', b'y', b'p', 0x01, 0x02];
    let mut reader = ByteReader::new(MemorySource::from_slice(&raw));

    assert_eq!(reader.read_u32_be().unwrap(), 24);
    assert_eq!(reader.read_fourcc().unwrap(), *b"ftyp");
    assert_eq!(reader.read_u16_be().unwrap(), 0x0102);

    // Truncated read produces UnexpectedEof.
    let err = reader.read_u8().unwrap_err();
    assert!(matches!(err, MediaError::UnexpectedEof));

    // Oversized allocation request is rejected before allocating.
    let mut reader2 = ByteReader::new(MemorySource::from_slice(&raw));
    let err2 = reader2.read_vec_bounded(1_000_000_000, 1024).unwrap_err();
    assert!(matches!(err2, MediaError::InvalidData(_)));
}

#[test]
fn stream_source_non_seekable_skip_and_position() {
    let payload = b"\x00\x00\x01moov\xFF\xFE\x80\x00\x00\x01".to_vec();
    let mut stream = StreamSource::new(Cursor::new(payload));

    assert!(!stream.is_seekable());
    assert_eq!(stream.len(), None);
    assert_eq!(stream.position().unwrap(), 0);
    assert!(matches!(
        stream.seek_to(0),
        Err(MediaError::UnsupportedFormat(_))
    ));

    stream.skip(3).unwrap();
    assert_eq!(stream.position().unwrap(), 3);

    let mut reader = ByteReader::new(stream);
    assert_eq!(reader.read_fourcc().unwrap(), *b"moov");
    assert_eq!(reader.read_i16_be().unwrap(), -2);
    assert_eq!(reader.read_u24_be().unwrap(), 0x80_0000);
    assert_eq!(reader.inner_mut().position().unwrap(), 12);

    let skip_err = reader.inner_mut().skip(10).unwrap_err();
    assert!(matches!(skip_err, MediaError::UnexpectedEof));
}
