[English](SECURITY.md) | [Türkçe](SECURITY.tr.md)

# Güvenlik Politikası

## Tehdit Modeli

Multimedya ayrıştırıcıları, demuxer'lar ve decoder'lar düzenli olarak yerel dosyalardan veya ağ akışlarından gelen güvenilmeyen ikili (binary) girdileri işler. Bu nedenle **prisM. Engine**, bozuk, kesilmiş ve kötü niyetli medya girdilerini birincil güvenlik konusu olarak ele alır:

- **Bellek güvenliği:** Varsayılan olarak güvenli Rust ile geliştirilir (`unsafe_code = "warn"`).
- **Sınırlı bellek tahsisi:** Kapsayıcı ve bit akışı ayrıştırıcıları, uzunluk ön eklerine doğrudan güvenmek yerine açık tahsis sınırları (ör. `ByteReader::read_vec_bounded`) uygulamalıdır.
- **Tamsayı taşması koruması:** Boyut, stride, zaman damgası ve tampon boyutu hesaplamaları denetimli (checked) aritmetik kullanmalıdır.
- **Kabuk/alt süreç çalıştırma yok:** Motor hiçbir zaman harici medya ikili dosyalarını (`ffmpeg`, `ffprobe` vb.) çalıştırmaz.

## Güvenlik Açığı Bildirme

Bir bellek güvenliği sorunu, sınır dışı okuma/yazma, sınırsız bellek tahsisi (DoS) veya ayrıştırıcı çökmesi tespit ederseniz:

1. Koordinasyon sağlanmadan önce istismar ayrıntılarını içeren herkese açık bir issue **açmayınız**.
2. Sorunu GitHub Güvenlik Tavsiyeleri (`Security` sekmesi -> `Report a vulnerability`) üzerinden depo yöneticisine (`MOzcelik14`) gizli olarak bildiriniz.
3. Minimal bir yeniden üretilebilir örnek veya bayt dizisi, etkilenen crate/sürüm ve gözlemlenen davranışı ekleyiniz.
