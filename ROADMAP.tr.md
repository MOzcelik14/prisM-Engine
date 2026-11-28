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

## Faz 2 — Kapsayıcı Desteği (MP4/MOV Demuxing — Tamamlandı)
- ISO BMFF kutu ayrıştırıcısı (`ftyp`, `moov`, `trak`, `mdia`, `stbl`, `mdat`)
- Örnek tablosu indeksleme (`stts`, `stsc`, `stsz`, `stco`/`co64`, `ctts`, `stss`)
- SMPTE `timecode` meta veri çıkarımı ile MP4/MOV `Demuxer` uygulaması
- Bellek içi keyframe indeksi ve GOP-duyarlı keyframe arama (`SeekMode::KeyframeBefore`)

**Çıkış Kriteri:** Tüm MP4/MOV test varlıklarının analizi ve ayrıştırılması referans paket sayılarını, PTS/DTS değerlerini ve keyframe konumlarını birebir eşler; kesilmiş/bozuk kutular sınırsız bellek tahsisi yapmadan hata döndürür.

## Faz 3 — Video Çözme ve Renk Dönüşümü (Devam Ediyor)
- [x] `media-video` içinde `Yuv420p -> Rgba8` renk dönüşümü (BT.601 / BT.709, Limited / Full aralık)
- [x] H.264/AVC NAL, RBSP, AVCC (`avcC`), Annex-B, SPS, PPS, SliceHeader ve CABAC aritmetik çözücü
- [x] **H.264/AVC 8-bit 4:2:0** makroblok yeniden yapılandırma (`I_PCM`, `I_16x16`, `I_4x4`, `P_Skip`, `P_L0_16x16`, çeyrek-piksel hareket dengeleme, deblocking filtresi ve DPB)
- [x] Kare-hassas arama yardımcısı (`media-engine` içinde `MediaSession::seek_frame_accurate`)
- [x] Yeniden kullanılabilir decoder oturum yaşam döngüsü (scrubbing sırasında `reset`)

**Çıkış Kriteri:** Çözülen `Yuv420p` kareleri tüm H.264 test kliplerinde referans decoder çıktısıyla bit-birebir (veya belgelenmiş yuvarlama eşiği içinde) eşleşir; 1080p kısa-GOP test kliplerinde soğuk keyframe-hedef araması release derlemede 50 ms altında tamamlanır.

## Faz 4 — Ses Altyapısı ve A/V Senkronizasyonu (Devam Ediyor)
- [x] Örnek formatı dönüşümü ve yeniden örnekleme (`convert_audio_frame`, `to_playback_s16le_48k_stereo`: `F32 Planar -> 48 kHz stereo I16 Interleaved`)
- [x] `CodecRegistry`'de kayıtlı `PcmDecoder` (`U8`/`I16`/`I32`/`F32`)
- [ ] Ses paketi çerçeveleme ve örnek-hassas PTS takibi
- [ ] MP4 içinde `AAC` ses çözücü

**Çıkış Kriteri:** Çözülen ses referans PCM ile `<= 1 LSB` içinde (tam sayı PCM için birebir) eşleşir ve 60+ dakikalık sentetik zaman çizelgesi testlerinde video akışlarıyla sıfır sapmalı tam sayı zaman hizalamasını korur.

---

## Kilometre Taşı: `triM.` Oynatma ve Scrubbing Geçişine Hazırlık
`prisM. Engine`'i `triM.`'in arka uç arayüzünün arkasına (strangler pattern) almadan önce:
- MP4/MOV + H.264/AVC + AAC/PCM çözme boru hattı `ffmpeg`/`ffprobe` başlatmadan uçtan uca çalışır
- Desteklenmeyen kodekler/kapsayıcılar deterministik olarak `MediaError::UnsupportedCodec` / `UnsupportedFormat` döndürerek `triM.`'in temiz fallback yapmasını sağlar
- Uzun süreli scrubbing/oynatma testi sınırlı RSS büyümesi gösterir (kare başına bellek sızıntısı yok)
- Çoklu klip paralel çözme `Send + Sync` altında doğrulanır

---

## Faz 5 — Kodlama ve Birleştirme (Dışa Aktarım Yolu)
- Yerel `Encoder` boru hattı (`H.264` + `AAC`) ve `Muxer` uygulaması (`MP4`)
- Bit hızı/CRF kontrolü, iptal kancaları ve meta veri koruma

**Çıkış Kriteri:** Dışa aktarılan MP4 dosyaları oynatılabilir ve kapsayıcı/bit akışı doğrulamasından hatasız geçer; dışa aktarım ortasında iptal kaynakları deterministik olarak temizler.

## Faz 6 — Performans ve Tampon Havuzlama
- Çerçeve tampon havuzlama (`FramePool` arayüzü) ve sıfır-kopya GPU düzlem aktarımı
- SIMD hızlandırma ve çok iş parçacıklı slice/çerçeve işleme
- Otomatik kıyaslamalar ve gerileme takibi

**Çıkış Kriteri:** Faz 3/4 temel ölçütlerine göre ölçülebilir hız ve bellek tahsisi iyileşmesi sağlanır.

## Faz 7 — Tam Uygulama Entegrasyonu
- **triM.** (oynatma, scrubbing, proxy/küçük resim/dalga formu, dışa aktarım), **steM.** ve **beaM.** ile tam entegrasyon
- `CodecRegistry` (ve gerekçelendirildiğinde `media-ffi`) üzerinden donanım hızlandırmalı arka uçlar

**Çıkış Kriteri:** **triM.** desteklenen formatlarda sıfır çalışma zamanı FFmpeg bağımlılığı ile uçtan uca kurgu iş akışlarını çalıştırır.
