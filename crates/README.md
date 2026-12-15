# Общее Rust-приложение

В [Cargo workspace](../Cargo.toml) входят переносимые модули, адаптеры и [headless-процесс](../apps/daemon/README.md). [Desktop](../apps/desktop/README.md) использует отдельный lockfile и те же Rust-пакеты по относительным путям. Границы проверяют [контрактные тесты](../TESTS/README.md).

| Каталог | Ответственность |
|---|---|
| terminal-domain | Типы и инварианты без UI/I/O |
| terminal-application | Use cases и порты |
| terminal-runtime | Владение, scheduler, события, lifecycle |
| terminal-graph | Компиляция и исполнение зависимостей |
| terminal-config | Template / Instance и версии конфигурации |
| terminal-analytics | Общие численные блоки |
| terminal-data | Каталог, нормализация, routes и coverage |
| terminal-storage | Реализации persistence ports |
| terminal-research | Replay и исследования |
| terminal-protocol | Версионированные wire DTO |
| terminal-ffi | UniFFI facade и native lifetime |
| terminal-update | Переносимая политика версий/совместимости |
