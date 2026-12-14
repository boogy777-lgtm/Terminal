# GitHub Releases adapter

Планируемая реализация `UpdateCatalog`/`ArtifactDownloader` для `boogy777-lgtm/Terminal`. Политика совместимости находится в `terminal-update`, platform installer — в платформенном слое.

Контракт: [UPD-01…10](../../../docs/Trading_Terminal_Specification.md) и [distribution](../../../docs/DISTRIBUTION.md). Установщик выбирает подписанный совместимый release по manifest; `app-debug.apk` из старого bootstrap автоматически не устанавливается.
