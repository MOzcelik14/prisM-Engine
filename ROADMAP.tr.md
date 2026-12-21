[English](ROADMAP.md) | [Türkçe](ROADMAP.tr.md)

# Yol Haritası

Bu yol haritası **prisM. Engine** için aşamalı mühendislik hedeflerini, motoru tamamen uygulamadan bağımsız tutarak **triM.**'in geçiş önceliklerine (oynatma, kare-hassas scrubbing, A/V senkronizasyonu ve dışa aktarım) göre sıralar. Tarihler bilinçli olarak eklenmemiştir; ilerleme ölçülebilir çıkış kriterlerine (exit criteria) bağlıdır.

## Faz 0 — Temel Altyapı (Tamamlandı)
- Cargo workspace (`media-core`, `media-io`, `media-container`, `media-video`, `media-audio`, `media-codecs`)
- Temel tipler (`Packet`, `Frame`, `TimeBase`, `Timestamp`, `Stream`, `MediaInfo`, `MediaError`)
- Sınırlı bellek tahsisli G/Ç soyutlamaları ve kapsayıcı/kodek arayüzleri
- İki dilli dokümantasyon ve Linux CI

**Çıkış Kriteri:** Workspace `-D warnings` ile derlenir, Clippy pedantic geçer ve tüm birim/entegrasyon/dokümantasyon testleri başarılı olur.

## Faz 1 — Medya G/Ç ve Bit Akışı Ayrıştırma (Tamamlandı)
- Tamponlu akış ve arama yapılamayan (non-seekable) `MediaSource` desteği
- H.264 SPS/PPS/slice başlıkları için Exp-Golomb (`ue(v)`, `se(v)`) destekli bit akışı okuyucusu (`BitReader`)
- Bozuk, kesilmiş ve taşma sınırındaki girdiler için test paketleri

**Çıkış Kriteri:** `BitReader`, Exp-Golomb ve bayt hizalama test vektörlerinin %100'ünden geçer; bozuk/kesilmiş girdiler paniklemeden deterministik `MediaError` döndürür.

## Faz 2 — Kapsayıcı Desteği (MP4/MOV, fMP4, MKV/WebM Demuxing — Tamamlandı)
- ISO BMFF kutu ayrıştırıcısı (`ftyp`, `moov`, `trak`, `mdia`, `stbl`, `mdat`) ve Parçalı MP4 (`moof`, `traf`, `trun`, `mvex`)
- Matroska / `WebM` EBML ayrıştırıcısı (`MkvDemuxer`, Xiph/Fixed/EBML lacing, bilinmeyen boyutlu cluster desteği)
- Örnek tablosu indeksleme (`stts`, `stsc`, `stsz`, `stco`/`co64`, `ctts`, `stss`) ve birleşik `probe_container` / `open_demuxer`
- SMPTE `timecode` meta veri çıkarımı ile MP4/MOV/MKV `Demuxer` uygulaması
- Bellek içi keyframe indeksi ve GOP-duyarlı keyframe arama (`SeekMode::KeyframeBefore`)

**Çıkış Kriteri:** Tüm MP4/MOV/fMP4/MKV test varlıklarının analizi ve ayrıştırılması referans paket sayılarını, PTS/DTS değerlerini ve keyframe konumlarını birebir eşler; kesilmiş/bozuk kutular sınırsız bellek tahsisi yapmadan hata döndürür.

## Faz 3 — Video Çözme ve Renk Dönüşümü (Tamamlandı)
- [x] `media-video` içinde `Yuv420p -> Rgba8` renk dönüşümü (BT.601 / BT.709 / BT.2020, Limited / Full aralık) ve `scale_video_frame` (Nearest / Bilinear / Bicubic)
- [x] H.264/AVC NAL, RBSP, AVCC (`avcC`), Annex-B, SPS, PPS (çoklu PPS), SliceHeader ve CABAC aritmetik çözücü
- [x] **H.264/AVC 8-bit 4:2:0** Baseline, Main (CABAC B-kareler + POC sıralama) ve High Profile (8x8 DCT, `Intra_8x8`, açık/örtük ağırlıklı tahmin, özel ölçekleme listeleri, kırpma, deblocking ve DPB)
- [x] Kare-hassas arama yardımcısı (`media-engine` içinde `MediaSession::seek_frame_accurate`)
- [x] Yeniden kullanılabilir decoder oturum yaşam döngüsü (scrubbing sırasında `reset`)

**Çıkış Kriteri:** Çözülen `Yuv420p` kareleri tüm H.264 test kliplerinde referans decoder çıktısıyla bit-birebir (veya belgelenmiş yuvarlama eşiği içinde) eşleşir; 1080p kısa-GOP test kliplerinde soğuk keyframe-hedef araması release derlemede 50 ms altında tamamlanır.

## Faz 4 — Ses Altyapısı ve A/V Senkronizasyonu (Tamamlandı)
- [x] Örnek formatı dönüşümü ve yeniden örnekleme (`convert_audio_frame`, `to_playback_s16le_48k_stereo`, 16-tap Hann windowed sinc yeniden örnekleyici)
- [x] `CodecRegistry`'de kayıtlı `PcmDecoder` (`U8`/`I16`/`I32`/`F32`) ve yerel `AacDecoder` (AAC-LC)
- [x] Ses paketi çerçeveleme, örnek-hassas PTS takibi, `MediaClock` ve `PlaybackController`
- [x] 60+ dakikalık sentetik A/V zaman çizelgesinde sıfır-sapmalı tam sayı zaman hizalaması testi

**Çıkış Kriteri:** Çözülen ses referans PCM ile `<= 1 LSB` içinde (tam sayı PCM için birebir) eşleşir ve 60+ dakikalık sentetik zaman çizelgesi testlerinde video akışlarıyla sıfır sapmalı tam sayı zaman hizalamasını korur.

---

## Kilometre Taşı: `triM.` Oynatma ve Scrubbing Geçişine Hazırlık (Tamamlandı)
`prisM. Engine`'i `triM.`'in arka uç arayüzünün arkasına (strangler pattern) almadan önce:
- [x] MP4/MOV/fMP4/MKV + H.264/AVC + AAC/PCM çözme boru hattı `ffmpeg`/`ffprobe` başlatmadan uçtan uca çalışır
- [x] Desteklenmeyen kodekler/kapsayıcılar deterministik olarak `MediaError::UnsupportedCodec` / `UnsupportedFormat` döndürerek `triM.`'in temiz fallback yapmasını sağlar
- [x] Uzun süreli scrubbing/oynatma testi sınırlı RSS büyümesi gösterir (kare başına bellek sızıntısı yok)
- [x] Çoklu klip paralel çözme `Send + Sync` altında doğrulanır

---

## Faz 5 — Kodlama ve Birleştirme (Dışa Aktarım Yolu — Tamamlandı)
- [x] ISO BMFF `Mp4Muxer`, `remux_to_mp4` / `remux_path_to_mp4` ve `prism_tool` CLI örneği
- [x] Yerel `Encoder` boru hattı: `H264Encoder` (Baseline `I_PCM` kayıpsız + `I_16x16` CAVLC + `avcC`), `AacEncoder` (AAC-LC `SCE`/`CPE` + `AudioSpecificConfig`), `PcmEncoder` ve `CodecRegistry::register_builtin_encoders`
- [x] QP/kalite kontrollü, işbirlikçi `CancellationToken` iptal kancalı ve akış meta veri korumalı `ExportSession`

**Çıkış Kriteri:** Dışa aktarılan MP4 dosyaları oynatılabilir ve kapsayıcı/bit akışı doğrulamasından hatasız geçer; dışa aktarım ortasında iptal kaynakları deterministik olarak temizler.

## Faz 6 — Performans ve Tampon Havuzlama (Tamamlandı)
- [x] Çerçeve tampon havuzlama (`FramePool` arayüzü, `VideoFramePool`, `PooledVideoFrame`, `_into`/`_pooled` API'leri, `MediaSession::next_video_frame_rgba_pooled`)
- [x] Sıfır-kopya GPU düzlem aktarımı (`FrameUploadView`, `PlaneDescriptor`, `VideoFrame::as_upload_view`)
- [x] Çok iş parçacıklı satır-şeridi video renk dönüşümü, sabit noktalı Bilinear ölçekleme ve ön-hesaplı tap ölçekleme (`std::thread::scope`)
- [x] Sıfır dış bağımlılıklı release benchmark paketi (`cargo bench -p media-engine`) ve CI duman testi

**Çıkış Kriteri:** Faz 3/4 temel ölçütlerine göre ölçülebilir hız ve bellek tahsisi iyileşmesi sağlanır.

## Faz 7 — Tam Uygulama Entegrasyonu (Devam Ediyor)
- [x] **triM.** (`trim-media` yerel analiz + kare çözme + sürekli ileri oynatma ve FFmpeg fallback) için `feat/prism-engine-integration` branch'i açıldı ve doğrulandı (**prisM. Engine** yalnızca **triM.** gibi video kurgu ve dönüştürme uygulamalarına odaklandığı için **steM.** gibi DAW'lar ve **beaM.** gibi fotoğraf uygulamaları kapsam dışıdır)
- [x] **triM.** H.264/AAC/MP4/MKV/WAV/Opus/AV1 yolları **prisM. Engine**'e geçirildi (`ThumbnailGenerator`, `WaveformGenerator`, `ExportSession` / `MkvMuxer` / `WavExportSession` ile `trim-export`, `proxy.rs` ve `PersistentSeekDecoder`; desteklenmeyen formatlar için FFmpeg fallback korunuyor)
- [x] `CabacMbState` yeniden kullanımı, DPB tampon havuzlama (`drain_frames` + `apply_mmco` + IDR geri dönüşümü), saf-Rust `OpusDecoder`/`OpusEncoder`, `Av1Decoder` (`rav1d` çok iş parçacıklı) / `Av1Encoder` (`rav1e`), `FlacEncoder` + `FlacExportSession`, `MkvMuxer`/`WebmMuxer`/`OggMuxer`/`WavMuxer` ve `MP4` fast-start (`moov`-before-`mdat`)
- [x] `H264Encoder` Baseline P-kare + yarım-piksel hareket kestirimi, SIMD uyumlu SAD hızlı yolları, `hw.rs` donanım algılama + `CodecRegistry` önceliği, `MediaSession::extract_thumbnail_strip` / `extract_waveform`, keyframe hizalı `remux_with_options`, `EbuR128Meter` + `SoftLimiter`, `CubeLut3d` + `Lanczos3`, RGBA8 kompozisyon/geçiş motoru (`composite_rgba8`, `render_transition_rgba8`), `VideoStabilizer` (deshake), `detect_scene_cuts` / `detect_silence` ve SRT/WebVTT `SubtitleTrack`
- [x] Linux `--features vaapi` ile alt-süreçsiz donanım decode (`MediaSession::open_path_prefer_hw`): `VaApiH264Decoder` (B-kare/POC/SPS kırpma), `VaApiHevcDecoder` (B-kare/`hvcC`) ve `VaApiVp9Decoder` Profile 0; canlı Intel iHD 24.1.0 GPU üzerinde doğrulandı
- [ ] 4K+ gerçek zamanlı kurgu ve dışa aktarım için donanım video kodlama (VA-API H.264/HEVC) ve çapraz platform GPU arka uçları (Windows NVDEC/D3D11VA, macOS VideoToolbox)

**Çıkış Kriteri:** **triM.** desteklenen formatlarda sıfır çalışma zamanı FFmpeg bağımlılığı ile uçtan uca kurgu iş akışlarını çalıştırır.
