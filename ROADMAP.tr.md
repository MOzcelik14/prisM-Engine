[English](ROADMAP.md) | [Türkçe](ROADMAP.tr.md)

# Yol Haritası

Bu yol haritası **prisM. Engine** için aşamalı mühendislik hedeflerini özetler. Gerçekçi olmayan tarihler bilinçli olarak eklenmemiştir; ilerleme keyfi teslim tarihlerine göre değil doğruluk, test kapsamı ve mimari sağlamlığa göre belirlenir.

## Faz 0 — Temel Altyapı (Mevcut)
- Cargo workspace kurulumu (`media-core`, `media-io`, `media-container`, `media-video`, `media-audio`, `media-codecs`)
- Temel tipler (`Packet`, `Frame`, `TimeBase`, `Timestamp`, `Stream`, `MediaInfo`, `MediaError`)
- Sınırlı bellek tahsisli G/Ç soyutlamaları ve kodek/kapsayıcı arayüzleri
- İki dilli dokümantasyon ve Mimari Karar Kayıtları (ADR)
- Linux CI (`rustfmt`, `clippy`, birim/entegrasyon/dokümantasyon testleri)

## Faz 1 — Medya G/Ç
- Tamponlu akış (streaming) ve arama yapılamayan (non-seekable) kaynak desteği
- Video başlıkları için Exp-Golomb (`ue(v)`, `se(v)`) destekli bit akışı okuyucusu (`BitReader`)
- Bozuk ve kesilmiş (truncated) girdi test paketleri

## Faz 2 — Kapsayıcı (Container) Desteği
- ISO BMFF (MP4/MOV) kutu ayrıştırıcısı (`ftyp`, `moov`, `trak`, `mdia`, `stbl`, `mdat`)
- Örnek tablosu indeksleme (`stts`, `stsc`, `stsz`, `stco`/`co64`, `ctts`, `stss`)
- `media-container::Demuxer` arayüzünü uygulayan MP4/MOV demuxer
- Keyframe tabanlı doğru kapsayıcı arama (seeking)

## Faz 3 — Video Çözme (Decoding)
- İlk kodek hedefi: **H.264/AVC 8-bit 4:2:0**
- Annex-B / AVCC NAL birimi ayrıştırma
- SPS, PPS ve slice başlığı çözme
- CAVLC ve CABAC entropi çözme
- Intra/inter tahmin (prediction), ters dönüşüm, ters nicemleme (dequantization) ve deblocking filtresi
- Çözülmüş Resim Tamponu (DPB) ve referans çerçeve yönetimi
- Harici test vektörlerine karşı referans çıktı doğrulaması

## Faz 4 — Ses Altyapısı
- Ses paketi çerçeveleme ve senkronizasyon
- İlk ses kodek desteği (ör. AAC / PCM / FLAC)
- Örnek formatı dönüşümü ve kanal yerleşimi eşleme

## Faz 5 — Kodlama (Encoding)
- Yerel kodlayıcı (encoder) boru hattı mimarisi (`media-codecs::Encoder`)
- Kapsayıcı birleştirme (`media-container::Muxer`) uygulaması
- Bit hızı kontrolü ve paketleme

## Faz 6 — Performans
- SIMD hızlandırma (platforma duyarlı yollar)
- Çok iş parçacıklı (multithreaded) çerçeve/slice işleme
- Tampon havuzlama (buffer pooling) ve sıfır-kopya (zero-copy) iyileştirmeleri
- Otomatik kıyaslamalar (benchmarks) ve gerileme takibi

## Faz 7 — Uygulama Entegrasyonu
- **triM** (video kurgu), **steM** (ses prodüksiyonu), **beaM** (görüntü işleme) ve diğer prisM Suite uygulamalarıyla entegrasyon
- Alt seviye tüketiciler için gerekirse kararlı genel motor arayüzü ve C/FFI API
