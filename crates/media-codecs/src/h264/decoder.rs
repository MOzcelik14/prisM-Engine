//! H.264/AVC [`Decoder`] implementation and built-in registry helper.

use std::collections::{HashMap, VecDeque};

use media_core::{CodecId, CodecParameters, FrameInfo, MediaError, Packet, Result};
use media_io::BitReader;
use media_video::{PixelFormat, VideoFrame};

use crate::decoder::{DecodedFrame, Decoder};
use crate::h264::cabac::CabacDecoder;
use crate::h264::deblock::deblock_frame;
use crate::h264::dpb::DecodedPictureBuffer;
use crate::h264::macroblock::{MacroblockContext, decode_cavlc_i_macroblock, decode_cavlc_p_slice};
use crate::h264::nal::{
    AvccConfig, NalUnitHeader, NalUnitType, remove_emulation_prevention_bytes, split_annex_b_nalus,
    split_avcc_nalus,
};
use crate::h264::pps::PictureParameterSet;
use crate::h264::slice::{SliceHeader, SliceType};
use crate::h264::sps::SequenceParameterSet;
use crate::registry::{CodecCapabilities, CodecDescriptor, CodecRegistry};

/// Registers built-in native decoders (`prism-h264`, `prism-aac`, `prism-pcm`) into `registry`.
pub fn register_builtin_decoders(registry: &mut CodecRegistry) {
    registry.register_decoder(
        CodecDescriptor {
            codec_id: CodecId::H264,
            implementation_name: "prism-h264",
            capabilities: CodecCapabilities {
                decode: true,
                encode: false,
                hardware_accelerated: false,
            },
        },
        Box::new(|params| Ok(Box::new(H264Decoder::new(params)?))),
    );
    registry.register_decoder(
        CodecDescriptor {
            codec_id: CodecId::Aac,
            implementation_name: "prism-aac",
            capabilities: CodecCapabilities {
                decode: true,
                encode: false,
                hardware_accelerated: false,
            },
        },
        Box::new(|params| Ok(Box::new(crate::aac::AacDecoder::new(params)?))),
    );
    registry.register_decoder(
        CodecDescriptor {
            codec_id: CodecId::Pcm,
            implementation_name: "prism-pcm",
            capabilities: CodecCapabilities {
                decode: true,
                encode: false,
                hardware_accelerated: false,
            },
        },
        Box::new(|params| Ok(Box::new(crate::pcm::PcmDecoder::new(params)?))),
    );
}

/// Native Rust H.264/AVC 8-bit 4:2:0 decoder.
pub struct H264Decoder {
    sps: HashMap<u32, SequenceParameterSet>,
    pps: HashMap<u32, PictureParameterSet>,
    nal_length_size: Option<u8>,
    dpb: DecodedPictureBuffer,
    pending_frames: VecDeque<VideoFrame>,
    flushed: bool,
}

impl H264Decoder {
    /// Creates a new `H264Decoder` from [`CodecParameters`], parsing `avcC` `extra_data`
    /// if provided.
    pub fn new(params: &CodecParameters) -> Result<Self> {
        if params.codec_id != CodecId::H264 {
            return Err(MediaError::UnsupportedCodec(params.codec_id.clone()));
        }

        let mut decoder = Self {
            sps: HashMap::new(),
            pps: HashMap::new(),
            nal_length_size: None,
            dpb: DecodedPictureBuffer::new(4),
            pending_frames: VecDeque::new(),
            flushed: false,
        };

        if !params.extra_data.is_empty() {
            let avcc = AvccConfig::parse(&params.extra_data)?;
            decoder.nal_length_size = Some(avcc.nal_length_size);
            for raw_sps in &avcc.sps {
                decoder.ingest_nal(raw_sps)?;
            }
            for raw_pps in &avcc.pps {
                decoder.ingest_nal(raw_pps)?;
            }
        }

        Ok(decoder)
    }

    fn ingest_nal(&mut self, nal: &[u8]) -> Result<()> {
        if nal.is_empty() {
            return Ok(());
        }
        let hdr = NalUnitHeader::parse(nal[0])?;
        let payload = &nal[1..];
        match hdr.unit_type {
            NalUnitType::Sps => {
                let sps = SequenceParameterSet::parse_rbsp(payload)?;
                self.dpb.set_max_ref_frames(sps.max_num_ref_frames as usize);
                self.sps.insert(sps.id, sps);
            }
            NalUnitType::Pps => {
                let pps = PictureParameterSet::parse_rbsp(payload)?;
                self.pps.insert(pps.id, pps);
            }
            _ => {}
        }
        Ok(())
    }

    fn decode_slice(
        &mut self,
        nal_payload: &[u8],
        hdr: NalUnitHeader,
        packet: &Packet,
    ) -> Result<VideoFrame> {
        let rbsp = remove_emulation_prevention_bytes(nal_payload);
        let mut br = BitReader::new(&rbsp);

        let pps = self.pps.values().next().ok_or_else(|| {
            MediaError::InvalidData("missing active PPS for H.264 slice".to_owned())
        })?;
        let sps = self.sps.get(&pps.sps_id).ok_or_else(|| {
            MediaError::InvalidData(format!("missing SPS {} referenced by PPS", pps.sps_id))
        })?;

        let slice = SliceHeader::parse_full(&mut br, hdr.unit_type, hdr.nal_ref_idc, sps, pps)?;
        if !matches!(slice.slice_type, SliceType::I | SliceType::P) {
            return Err(MediaError::UnsupportedFormat(format!(
                "H.264 slice type {:?} decoding is not yet implemented",
                slice.slice_type
            )));
        }

        if hdr.unit_type == NalUnitType::SliceIdr {
            self.dpb.clear();
        }

        let width = sps.display_width();
        let height = sps.display_height();
        if width == 0 || height == 0 || sps.chroma_format_idc != 1 || sps.bit_depth_luma != 8 {
            return Err(MediaError::UnsupportedFormat(
                "only 8-bit 4:2:0 H.264 frames are supported".to_owned(),
            ));
        }

        let mb_w = (sps.pic_width_in_mbs_minus1 + 1) as usize;
        let mb_h = (sps.pic_height_in_map_units_minus1 + 1) as usize;
        let total_mbs = mb_w * mb_h;

        let mut frame = VideoFrame::allocate(
            sps.coded_width(),
            sps.coded_height(),
            PixelFormat::Yuv420p,
            FrameInfo {
                pts: packet.pts,
                dts: packet.dts,
                duration: packet.duration,
                time_base: packet.time_base,
                is_keyframe: hdr.unit_type == NalUnitType::SliceIdr,
            },
        )?;

        if pps.cabac {
            if slice.slice_type != SliceType::I {
                return Err(MediaError::UnsupportedFormat(
                    "CABAC P-slice decoding is not yet implemented".to_owned(),
                ));
            }
            decode_ipcm_cabac(&mut br, &mut frame, mb_w, total_mbs)?;
        } else {
            let slice_qp = 26 + pps.pic_init_qp_minus26 + slice.slice_qp_delta;
            let mut mb_ctx = MacroblockContext::new(mb_w, mb_h, slice_qp);
            mb_ctx.chroma_qp_index_offset = pps.chroma_qp_index_offset;
            match slice.slice_type {
                SliceType::I => {
                    for mb_idx in 0..total_mbs {
                        decode_cavlc_i_macroblock(&mut br, &mut frame, &mut mb_ctx, mb_idx)?;
                    }
                }
                SliceType::P => {
                    if self.dpb.is_empty() {
                        return Err(MediaError::InvalidData(
                            "P-slice requires a reference frame in DPB".to_owned(),
                        ));
                    }
                    decode_cavlc_p_slice(
                        &mut br,
                        &mut frame,
                        &self.dpb,
                        slice.num_ref_idx_l0_active_minus1,
                        &mut mb_ctx,
                        total_mbs,
                    )?;
                }
                _ => unreachable!(),
            }
            deblock_frame(&mut frame, mb_w, mb_h, &mb_ctx.mb_qps, &mb_ctx.mb_is_intra);
        }

        if hdr.nal_ref_idc != 0 {
            let poc =
                i32::try_from(slice.pic_order_cnt_lsb.unwrap_or(slice.frame_num)).unwrap_or(0);
            self.dpb.push_reference(frame.clone(), slice.frame_num, poc);
        }

        Ok(frame)
    }
}

fn decode_ipcm_cabac(
    br: &mut BitReader<'_>,
    frame: &mut VideoFrame,
    mb_w: usize,
    total_mbs: usize,
) -> Result<()> {
    br.align_to_byte();
    let remaining = br.read_aligned_bytes(br.bytes_remaining())?;
    let mut cabac = CabacDecoder::new(remaining)?;
    for mb_idx in 0..total_mbs {
        if cabac.decode_terminate()? != 1 {
            return Err(MediaError::UnsupportedFormat(
                "CABAC non-I_PCM macroblock reconstruction not yet implemented".to_owned(),
            ));
        }
        let mut raw = [0_u8; 384];
        for byte in &mut raw {
            let mut val = 0_u8;
            for _ in 0..8 {
                val = (val << 1) | cabac.decode_bypass()?;
            }
            *byte = val;
        }
        write_ipcm_macroblock(frame, mb_idx, mb_w, &raw);
    }
    Ok(())
}

fn write_ipcm_macroblock(frame: &mut VideoFrame, mb_idx: usize, mb_w: usize, raw: &[u8]) {
    let mb_x = mb_idx % mb_w;
    let mb_y = mb_idx / mb_w;
    let planes = frame.buffer.planes_mut();

    let y_stride = planes[0].stride();
    let y_data = planes[0].data_mut();
    for row in 0..16 {
        let dst = (mb_y * 16 + row) * y_stride + mb_x * 16;
        let src = row * 16;
        y_data[dst..dst + 16].copy_from_slice(&raw[src..src + 16]);
    }

    let u_stride = planes[1].stride();
    let u_data = planes[1].data_mut();
    for row in 0..8 {
        let dst = (mb_y * 8 + row) * u_stride + mb_x * 8;
        let src = 256 + row * 8;
        u_data[dst..dst + 8].copy_from_slice(&raw[src..src + 8]);
    }

    let v_stride = planes[2].stride();
    let v_data = planes[2].data_mut();
    for row in 0..8 {
        let dst = (mb_y * 8 + row) * v_stride + mb_x * 8;
        let src = 320 + row * 8;
        v_data[dst..dst + 8].copy_from_slice(&raw[src..src + 8]);
    }
}

impl Decoder for H264Decoder {
    fn codec_id(&self) -> CodecId {
        CodecId::H264
    }

    fn send_packet(&mut self, packet: &Packet) -> Result<()> {
        self.flushed = false;
        let nalus: Vec<&[u8]> = if let Some(len_size) = self.nal_length_size {
            split_avcc_nalus(&packet.data, len_size)?
        } else {
            split_annex_b_nalus(&packet.data)
        };

        for nal in nalus {
            if nal.is_empty() {
                continue;
            }
            let hdr = NalUnitHeader::parse(nal[0])?;
            match hdr.unit_type {
                NalUnitType::Sps | NalUnitType::Pps => self.ingest_nal(nal)?,
                NalUnitType::SliceIdr | NalUnitType::SliceNonIdr => {
                    let frame = self.decode_slice(&nal[1..], hdr, packet)?;
                    self.pending_frames.push_back(frame);
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn receive_frame(&mut self) -> Result<DecodedFrame> {
        if let Some(frame) = self.pending_frames.pop_front() {
            return Ok(DecodedFrame::Video(frame));
        }
        if self.flushed {
            Err(MediaError::EndOfStream)
        } else {
            Err(MediaError::NeedMoreData)
        }
    }

    fn flush(&mut self) -> Result<()> {
        self.flushed = true;
        Ok(())
    }

    fn reset(&mut self) {
        self.pending_frames.clear();
        self.dpb.clear();
        self.flushed = false;
    }
}
