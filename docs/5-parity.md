# 5 — parity

Статус: draft

## Цель

Feature parity с zstd-rs: реализовать то, что было отложено из 1.3 (bulk/stream WriteBuf, `set_parameter`, dict-типы), и проверить полный parity public API.

## Чеклист

- [ ] 5.1 — bulk/stream: WriteBuf-реализация ([5.1-bulk-stream-writebuf.md](5.1-bulk-stream-writebuf.md))
- [ ] 5.2 — `set_parameter` generic ([5.2-set-parameter.md](5.2-set-parameter.md))
- [ ] 5.3 — dict-типы: `as_cdict`/`as_ddict`/`from_cdict` ([5.3-dict-types.md](5.3-dict-types.md))
- [ ] 5.4 — полный parity-аудит public API ([5.4-parity-audit.md](5.4-parity-audit.md))
- [ ] 5.5 — public bulk `windowLog` override + w14/w17 golden tests ([5.5-windowlog-override.md](5.5-windowlog-override.md))
- [ ] 5.6 — port LDM ([5.6-ldm-port.md](5.6-ldm-port.md))
- [ ] 5.7 — RFC 9659 8 MB window cap ([5.7-rfc9659-window-cap.md](5.7-rfc9659-window-cap.md))

## DoD

Все заглушки 1.3 реализованы (или осознанно отложены); public API rustdz совпадает с zstd-rs по именам/сигнатурам/поведению.

## Примечание

Зависит от Phase 2/3 (типы параметров, контексты) и Phase 4 (dict-типы). Модуль может состоять из субмодулей; файлы не привязаны к имени модуля.
