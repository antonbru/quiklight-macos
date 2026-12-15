## Что и зачем

<!-- Суть изменения и причина. Для правок протокола — сверка с `docs/PROTOCOL.md`. -->

## Как проверено

- [ ] `cargo fmt --all`
- [ ] `cargo test --workspace`
- [ ] `cargo clippy --workspace --all-targets` — без предупреждений
- [ ] Для правок протокола: hex-векторы совпадают с `docs/PROTOCOL.md` и тестами
- [ ] Для updater/релиза: манифест и проверки в `docs/ARCHITECTURE.md` актуальны
- [ ] Проверено на железе (если применимо)
