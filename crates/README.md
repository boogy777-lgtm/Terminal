# Общее Rust-приложение

Каталоги обозначают выбранные границы. `Cargo.toml` и рабочие crates создаются на P0 вместе с первым сквозным сценарием; пустая библиотека не имитирует реализованное ядро.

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
