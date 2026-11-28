[English](test-assets-plan.md) | [Türkçe](test-assets-plan.tr.md)

# Test Varlıkları Planı (Lisans Temiz)

MP4/MOV demuxing (Faz 2), H.264 8-bit 4:2:0 çözme (Faz 3) ve AAC/PCM ses çözme (Faz 4) aşamalarını telif veya lisans sorunu oluşturmadan doğrulamak için **prisM. Engine**, **sentetik olarak yeniden üretilebilir** ve **açık uyumluluk** test varlıkları kullanır.

## 1. Sentetik Klipler (Yerel / CI Geliştirme Betikleriyle Üretilen)
Geliştirme/CI sırasında harici olarak `ffmpeg` ile deterministik parametrelerle üretilir (motor çalışma zamanında asla kullanılmaz):

| Varlık Adı | Kapsayıcı / Kodekler | Amaç |
| :--- | :--- | :--- |
| `synth_320x240_30fps_intra.mp4` | MP4 / H.264 Baseline (tümü IDR) + sessiz PCM/AAC | Hızlı doğrulama, yalnızca-intra çözme, keyframe indeksi |
| `synth_320x240_24000_1001_gop.mp4` | MP4 / H.264 Main (CABAC, B-kareler, 23.976 fps) + AAC 48kHz stereo | DPB yeniden sıralama, `ctts` PTS/DTS farkı, NTSC rasyonel zaman tabanı, A/V senkron |
| `synth_odd_dims_322x182.mp4` | MP4 / H.264 High 4:2:0 (16'nın katı olmayan boyutlar) | Kırpma dikdörtgeni (`frame_cropping_flag`), düzlem stride yönetimi |
| `synth_color_bt709_limited.mp4` | MP4 / H.264 + SMPTE `tmcd` izi | `Yuv420p -> Rgba8` renk doğruluğu ve SMPTE başlangıç timecode ayrıştırma |
| `adversarial_truncated_*.mp4` | Kesilmiş / bozuk kutular ve NALU'lar | Paniksiz, sınırlı bellek tahsisli, deterministik `MediaError` kontrolleri |

## 2. Harici Uyumluluk Vektörleri (Opsiyonel)
- Referans YUV özetlerine (SHA-256) karşı CAVLC, CABAC, deblocking ve DPB referans yönetimini doğrulamak için **ITU-T H.264 Uyumluluk Bit Akışları**.

## 3. Depo Temizliği
- Büyük ikili medya dosyalarını doğrudan Git geçmişine **eklemeyiniz**.
- Faz 2'de yeniden üretilebilir bir üretim betiği (`scripts/gen_test_assets.sh`) sağlayıp beklenen referans SHA-256 / kare sayısı bildirimlerini Git'te tutunuz.
