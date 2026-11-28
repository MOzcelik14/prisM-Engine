[English](CONTRIBUTING.md) | [Türkçe](CONTRIBUTING.tr.md)

# prisM. Engine'e Katkıda Bulunma

**prisM. Engine** projesine gösterdiğiniz ilgi için teşekkür ederiz. Katkılar ve teknik tartışmalar hem **İngilizce** hem de **Türkçe** olarak memnuniyetle karşılanır.

## Mühendislik Standartları

1. **Optimizasyondan önce doğruluk:** Her yeni ayrıştırıcı (parser), demuxer veya kodek bileşeni; bozuk, kesilmiş (truncated) ve kötü niyetli girdileri paniklemeden güvenli biçimde işlemelidir.
2. **FFmpeg çalışma zamanı bağımlılığı yok:** `ffmpeg`, `ffprobe` veya `ffplay` bağımlılıkları ya da alt süreç çağrıları eklemeyiniz.
3. **Asgari bağımlılık:** Harici crate'ler lisans, bakım, güvenlik ve taşınabilirlik açısından gerekçelendirilmelidir.
4. **Unsafe Rust politikası:** `unsafe` yalnızca teknik olarak gerekçelendirildiğinde (ör. izole FFI veya SIMD) kullanılabilir ve tüm değişmezleri belgeleyen bir `// SAFETY:` yorumu içermelidir.
5. **Kaynak kod dili:** Tüm tanımlayıcılar, tipler, kod yorumları, dokümantasyon yorumları, hata mesajları ve commit mesajları **İngilizce** olmalıdır.

## İki Dilli Dokümantasyon Politikası

Tüm ana belgeler (`README`, `ARCHITECTURE`, `ROADMAP`, `CONTRIBUTING`, `SECURITY` ve ADR'ler) hem İngilizce hem de Türkçe (`.tr.md`) olarak tutulur. Bu belgelerden birini güncellerken teknik tutarlılığı korumak için her iki dil sürümünü birlikte güncelleyiniz.

## Commit Kuralları

[Conventional Commits](https://www.conventionalcommits.org/) standardını kullanınız:
- `feat:` yeni özellik veya crate yeteneği
- `fix:` hata düzeltmesi
- `docs:` dokümantasyon veya ADR güncellemeleri
- `refactor:` davranış değişikliği olmadan iç yeniden yapılandırma
- `test:` test ekleme veya iyileştirme
- `build:` workspace, bağımlılık veya araç zinciri değişiklikleri
- `ci:` CI iş akışı güncellemeleri
- `perf:` performans iyileştirmeleri

## Gönderim Öncesi Kontroller

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets
cargo test --doc --workspace
```
