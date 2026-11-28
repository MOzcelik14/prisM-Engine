[English](0002-ffmpeg-independence.md) | [Türkçe](0002-ffmpeg-independence.tr.md)

# ADR 0002: FFmpeg Bağımsızlığı

## Durum
Kabul Edildi

## Bağlam
Birçok multimedya aracı `ffmpeg`/`ffprobe` komut satırı ikililerini sarmalar veya doğrudan `libav*` kütüphanelerine bağlanır. Bu yaklaşım motoru harici süreç yönetimine, lisans kısıtlarına ve opak iç duruma bağımlı kılar.

## Karar
1. **FFmpeg, prisM. Engine için bir çalışma zamanı bağımlılığı değildir.**
2. Motor hiçbir zaman `ffmpeg`, `ffprobe` veya `ffplay` alt süreçleri başlatmaz.
3. FFmpeg yalnızca geliştirme sırasında referans çözme/kodlama, test verisi üretimi, çıktı doğrulama ve performans kıyaslaması için harici olarak kullanılabilir.

## Sonuçlar
- Masaüstü ve korumalı (sandboxed) ortamlarda öngörülebilir, gömülebilir kütüphane davranışı.
- Bellek sahipliği, çerçeve yaşam döngüsü, hata raporlama ve lisanslama üzerinde tam kontrol.
- Demuxer (MP4/MOV) ve kodekler (H.264/AVC) için daha yüksek başlangıç mühendislik yatırımı; aşamalı kilometre taşlarıyla yönetilir.
