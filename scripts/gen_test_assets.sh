#!/usr/bin/env bash
set -euo pipefail

# Generates licensing-clean synthetic MP4/MOV/H.264 test fixtures into target/test-assets/
# for external development & reference comparison (never used at engine runtime).

OUT_DIR="${1:-target/test-assets}"
mkdir -p "$OUT_DIR"

# 1. 64x64 Baseline all-IDR H.264 MP4 + reference YUV420p
ffmpeg -y -v error \
  -f lavfi -i "color=c=blue:s=64x64:d=0.2:r=25" \
  -c:v libx264 -profile:v baseline -level 3.0 -pix_fmt yuv420p -g 1 -crf 18 \
  "$OUT_DIR/synth_64x64_baseline_intra.mp4"

ffmpeg -y -v error -i "$OUT_DIR/synth_64x64_baseline_intra.mp4" \
  -f rawvideo -pix_fmt yuv420p "$OUT_DIR/synth_64x64_baseline_intra.yuv"

# 2. 64x64 Baseline GOP (I + P frames) MP4 + reference YUV420p
ffmpeg -y -v error \
  -f lavfi -i "testsrc2=s=64x64:d=0.2:r=25" \
  -c:v libx264 -profile:v baseline -level 3.0 -pix_fmt yuv420p -g 5 -bf 0 -crf 20 \
  "$OUT_DIR/synth_64x64_baseline_gop.mp4"

ffmpeg -y -v error -i "$OUT_DIR/synth_64x64_baseline_gop.mp4" \
  -f rawvideo -pix_fmt yuv420p "$OUT_DIR/synth_64x64_baseline_gop.yuv"

# 3. 64x64 MOV with Baseline H.264 + PCM s16le 48kHz stereo
ffmpeg -y -v error \
  -f lavfi -i "color=c=red:s=64x64:d=0.2:r=25" \
  -f lavfi -i "sine=frequency=440:sample_rate=48000:duration=0.2" \
  -ac 2 -c:v libx264 -profile:v baseline -pix_fmt yuv420p -g 1 \
  -c:a pcm_s16le "$OUT_DIR/synth_64x64_h264_pcm.mov"

# 4. 64x64 MP4 with Baseline H.264 + AAC-LC 48kHz stereo + reference decoded f32le PCM
ffmpeg -y -v error \
  -f lavfi -i "testsrc2=s=64x64:d=0.2:r=25" \
  -f lavfi -i "sine=frequency=440:sample_rate=48000:duration=0.2" \
  -ac 2 -c:v libx264 -profile:v baseline -level 3.0 -pix_fmt yuv420p -g 5 -bf 0 -crf 20 \
  -c:a aac -b:a 128k "$OUT_DIR/synth_64x64_h264_aac.mp4"

ffmpeg -y -v error -i "$OUT_DIR/synth_64x64_h264_aac.mp4" \
  -f f32le -acodec pcm_f32le "$OUT_DIR/synth_64x64_h264_aac.f32"

# 5. 64x64 Main Profile CABAC all-IDR MP4 + reference YUV420p
ffmpeg -y -v error \
  -f lavfi -i "testsrc2=s=64x64:d=0.2:r=25" \
  -c:v libx264 -profile:v main -level 3.0 -pix_fmt yuv420p -g 1 -crf 18 \
  "$OUT_DIR/synth_64x64_main_cabac_intra.mp4"

ffmpeg -y -v error -i "$OUT_DIR/synth_64x64_main_cabac_intra.mp4" \
  -f rawvideo -pix_fmt yuv420p "$OUT_DIR/synth_64x64_main_cabac_intra.yuv"

# 6. 64x64 Main Profile CABAC GOP (I + P frames) MP4 + reference YUV420p
ffmpeg -y -v error \
  -f lavfi -i "testsrc2=s=64x64:d=0.2:r=25" \
  -c:v libx264 -profile:v main -level 3.0 -pix_fmt yuv420p -g 5 -bf 0 -weightp 0 -crf 20 \
  "$OUT_DIR/synth_64x64_main_cabac_gop.mp4"

ffmpeg -y -v error -i "$OUT_DIR/synth_64x64_main_cabac_gop.mp4" \
  -f rawvideo -pix_fmt yuv420p "$OUT_DIR/synth_64x64_main_cabac_gop.yuv"

# 7. 64x64 Main Profile CABAC B-frames GOP (I + P + B frames) MP4 + reference YUV420p
ffmpeg -y -v error \
  -f lavfi -i "testsrc2=s=64x64:d=0.32:r=25" \
  -c:v libx264 -profile:v main -level 3.0 -pix_fmt yuv420p -g 8 -bf 2 -weightp 0 -crf 20 \
  "$OUT_DIR/synth_64x64_main_cabac_bframes.mp4"

ffmpeg -y -v error -i "$OUT_DIR/synth_64x64_main_cabac_bframes.mp4" \
  -f rawvideo -pix_fmt yuv420p "$OUT_DIR/synth_64x64_main_cabac_bframes.yuv"

# 8. 64x64 default High Profile x264 (weighted pred + 8x8 DCT + B-frames) MP4 + reference YUV420p
ffmpeg -y -v error \
  -f lavfi -i "testsrc2=s=64x64:d=0.32:r=25" \
  -c:v libx264 -pix_fmt yuv420p -g 8 -bf 2 -crf 20 \
  "$OUT_DIR/synth_64x64_high_default.mp4"

ffmpeg -y -v error -i "$OUT_DIR/synth_64x64_high_default.mp4" \
  -f rawvideo -pix_fmt yuv420p "$OUT_DIR/synth_64x64_high_default.yuv"

# 9. 320x180 (non-mod16 cropped) High Profile x264 with JVT custom scaling lists + multi-ref B-pyramid
ffmpeg -y -v error \
  -f lavfi -i "testsrc2=s=320x180:d=0.48:r=25" \
  -c:v libx264 -pix_fmt yuv420p -g 12 -bf 2 -crf 22 -x264-params "cqm=jvt:ref=3:b-pyramid=normal" \
  "$OUT_DIR/synth_320x180_high_cqm_multiref.mp4"

ffmpeg -y -v error -i "$OUT_DIR/synth_320x180_high_cqm_multiref.mp4" \
  -f rawvideo -pix_fmt yuv420p "$OUT_DIR/synth_320x180_high_cqm_multiref.yuv"

# 10. 64x64 Fragmented MP4 (empty_moov + moof/traf/trun) with High Profile H.264 B-frames + AAC-LC
ffmpeg -y -v error \
  -f lavfi -i "testsrc2=s=64x64:d=0.32:r=25" \
  -f lavfi -i "sine=frequency=440:sample_rate=48000:duration=0.32" \
  -ac 2 -c:v libx264 -pix_fmt yuv420p -g 4 -bf 2 -crf 20 \
  -c:a aac -b:a 128k \
  -movflags frag_keyframe+empty_moov+default_base_moof \
  "$OUT_DIR/synth_64x64_fmp4_h264_aac.mp4"

ffmpeg -y -v error -i "$OUT_DIR/synth_64x64_fmp4_h264_aac.mp4" \
  -fps_mode passthrough -f rawvideo -pix_fmt yuv420p "$OUT_DIR/synth_64x64_fmp4_h264_aac.yuv"

# 11. 64x64 Matroska (.mkv) with High Profile H.264 B-frames + AAC-LC
ffmpeg -y -v error \
  -f lavfi -i "testsrc2=s=64x64:d=0.32:r=25" \
  -f lavfi -i "sine=frequency=440:sample_rate=48000:duration=0.32" \
  -ac 2 -c:v libx264 -pix_fmt yuv420p -g 4 -bf 2 -crf 20 \
  -c:a aac -b:a 128k \
  "$OUT_DIR/synth_64x64_h264_aac.mkv"

ffmpeg -y -v error -i "$OUT_DIR/synth_64x64_h264_aac.mkv" \
  -fps_mode passthrough -f rawvideo -pix_fmt yuv420p "$OUT_DIR/synth_64x64_h264_aac_mkv.yuv"

echo "Generated test assets in $OUT_DIR:"
ls -lh "$OUT_DIR"
