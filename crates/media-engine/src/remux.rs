//! High-level lossless remuxing helpers.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Seek, Write};
use std::path::Path;

use media_container::{Demuxer, Mp4Muxer, Muxer, open_demuxer};
use media_core::{MediaError, Result};
use media_io::FileSource;

/// Summary counters returned by [`remux_to_mp4`] and [`remux_path_to_mp4`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemuxStats {
    /// Number of elementary streams registered in the output container.
    pub streams: usize,
    /// Total number of compressed packets copied into the output container.
    pub packets: u64,
    /// Total payload bytes written into `mdat`.
    pub bytes: u64,
}

/// Losslessly remuxes all supported packets from `demuxer` into an MP4 container written to `writer`.
pub fn remux_to_mp4<D: Demuxer, W: Write + Seek + Send>(
    demuxer: &mut D,
    writer: W,
) -> Result<RemuxStats> {
    let mut muxer = Mp4Muxer::new(writer);
    let mut id_map = HashMap::new();
    let mut registered = 0_usize;

    for stream in &demuxer.media_info().streams {
        let out_id = muxer.add_stream(stream)?;
        id_map.insert(stream.id, out_id);
        registered += 1;
    }

    muxer.write_header()?;

    let mut packets = 0_u64;
    let mut bytes = 0_u64;
    loop {
        match demuxer.next_packet() {
            Ok(mut pkt) => {
                if let Some(&out_id) = id_map.get(&pkt.stream_id) {
                    let payload_len = pkt.data.len() as u64;
                    pkt.stream_id = out_id;
                    muxer.write_packet(&pkt)?;
                    packets += 1;
                    bytes = bytes.saturating_add(payload_len);
                }
            }
            Err(MediaError::EndOfStream) => break,
            Err(err) => return Err(err),
        }
    }

    muxer.finalize()?;
    Ok(RemuxStats {
        streams: registered,
        packets,
        bytes,
    })
}

/// Opens `input` via automatic container detection and losslessly remuxes it into `output` (MP4).
pub fn remux_path_to_mp4(input: impl AsRef<Path>, output: impl AsRef<Path>) -> Result<RemuxStats> {
    let mut demuxer = open_demuxer(FileSource::open(input)?)?;
    let out_file = BufWriter::new(File::create(output)?);
    remux_to_mp4(&mut demuxer, out_file)
}
