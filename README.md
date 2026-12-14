# Trading Intelligence Terminal

Модульный терминал анализа рынков с общим Rust-ядром и интерфейсами Desktop / Android.

## Текущее состояние

В репозитории есть работающий **Android Hello World на Java** и архитектурная основа проекта. Аналитическое ядро, адаптеры данных, Compose UI, восстановление, updater и интеграция с Яндексом описаны требованиями; их реализация начинается с P0. Наличие каталога не означает наличие готового компонента.

## Документация

- [Спецификация 0.6](docs/Trading_Terminal_Specification.md) — канонический документ, 87 критериев приёмки.
- [Правила репозитория](docs/REPOSITORY_RULES.md) — границы кода и проверяемые инварианты.
- [План реализации](docs/ROADMAP.md) — этапы и текущая точка входа.
- [Выпуск и обновления](docs/DISTRIBUTION.md) — GitHub Releases, подписи и восстановление состояния.
- [Архитектурные решения](docs/ADR/README.md).
- [Аудит Aquilum](docs/research/Aquilum_Yandex_Audit.md) — исходники, ограничения и точные ссылки.
- [Аудит производительности OpenECraft](docs/research/OpenECraft_Performance_Audit.md) — PR, реальные Vec/SQLite-механизмы и границы переносимости.
- [Примеры конфигураций](configs/examples/README.md).

## Архитектура

| Часть | Выбор |
|---|---|
| Ядро | Rust; Graph + Event Bus + Template / Instance |
| Границы | Hexagonal Architecture / Ports & Adapters |
| Desktop | GPUI + GPUI Kit |
| Android | Kotlin + Jetpack Compose + UniFFI |
| Данные | Finam Trade API и MOEX ISS; TradingView — условная интеграция |
| История | rusqlite/SQLite с одним DB worker; личный архив сегментов и manifests на Яндекс.Диске |
| Расчёт | Компилируемый план, потоковые kernels, переиспользуемые Vec/окна/слоты/scratch и измеряемый бюджет |
| AI | DeepSeek Harness как клиент API ядра |
| Постоянный мониторинг | Headless-владелец; локальный режим восстанавливается после перерыва |

Личное приложение рассчитано на одного пользователя без конкурентной записи. Устройства продолжают запись архива последовательно.

Полностью закрытое локальное приложение не выполняет вычисления. При открытии оно должно восстановить checkpoint, догрузить доступную историю, пересчитать зависимые блоки и показать фактическое время актуальности. Пропущенная история тиков не восстанавливается из OHLCV.

## Структура

| Каталог | Назначение |
|---|---|
| `app/` | Существующий Android Gradle-модуль |
| `apps/` | Целевые composition roots Desktop / Android / daemon |
| `crates/` | Границы общего Rust-приложения; Cargo workspace создаётся на P0 |
| `adapters/` | Поставщики, GitHub Releases, API и интеграция Harness |
| `library/` | Определения блоков, регионов, гипотез, моделей и виджетов |
| `templates/`, `instances/`, `workspaces/` | Версионируемые определения и безопасные примеры |
| `schemas/`, `fixtures/`, `TESTS/` | Контракты и будущие поведенческие проверки |
| `docs/`, `configs/examples/` | Документация и примеры политик |
| `checks/`, `protocols/` | Импортированный workflow и проверка публикации |

## Workflow

Входная точка для агента: [AGENTS.md](AGENTS.md). Процесс установлен из собственного [workflow-playbook](https://github.com/boogy777-lgtm/workflow-playbook/tree/187af7951f51703126b1baa0a6f3b430162070f1/workflow).

Источник, commit и хеши импортированных файлов записаны в [workflow-source.json](docs/workflow-source.json). Проектные требования и состояние находятся в [REQUIREMENTS.md](REQUIREMENTS.md), [LAST_STATE.md](LAST_STATE.md) и [todo.md](todo.md).

## Сборка текущего Android bootstrap

Открыть корень в Android Studio либо выполнить при установленном Android SDK и Gradle 8.9:

```sh
gradle assembleDebug
```

APK: `app/build/outputs/apk/debug/app-debug.apk`. Текущие параметры: `minSdk 23`, `targetSdk 35`, `compileSdk 35`, Java 17. Они описывают bootstrap; целевые версии Compose/NDK/Rust закрепляются на P0.

Workflow **Android APK** собирает debug APK при изменениях Android/build-конфигурации и по ручному запуску. Результат сохраняется как Actions artifact. Существующий `v1.0.0/app-debug.apk` не является производственным каналом обновлений; новые стабильные выпуски требуют release-контракта и постоянного ключа подписи.
