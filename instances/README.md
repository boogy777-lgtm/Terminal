# Как подключить инструмент

В Android откройте нужный список в «Обзоре», найдите бумагу по коду или названию и добавьте её. Для собственной конфигурации расчёта используйте JSON-пресет. Команды ниже выполняются из корня репозитория.

## Пример: GAZP с дневными EMA 21 и 50

```sh
cargo run --locked -p terminal-daemon -- preset --config instances/examples.json --config instances/gazp.daily.json --instance gazp.daily
```

Файл [gazp.daily.json](gazp.daily.json) ссылается на `analysis.base@1.0.0` и его закреплённые определения в [examples.json](examples.json). Порядок файлов неважен. В ответе проверьте `config.instrument = GAZP`, `frames = ["d1"]`, `periods = [21, 50]` и происхождение параметров в `provenance`. До подачи истории `matrix` равна `null`. [default.json](default.json) — самостоятельный стартовый набор, он не нужен этой команде.

1. Скопируйте `gazp.daily.json` под своим именем. Укажите уникальный `id`, точный код `instrument` и идентификатор ряда `series_ref`. При смене площадки, режима торгов, базиса цены или политики корректировок используйте другой ряд. Для новой привязки не переиспользуйте старое имя хранилища.
2. Укажите периоды и календарь. Для нескольких таймфреймов есть образцы `sber.full` и `ydex.compact` в `examples.json`. В команде замените путь ко второму файлу и значение `--instance`. [Схемы](../schemas/README.md) описывают формат. Изменение параметров экземпляра не требует изменения хеша родительского шаблона.
3. Для локального расчёта добавьте `--history recent.json`. Возьмите [формат входных свечей](../apps/daemon/README.md), замените `instrument` и `series_ref` на значения нового экземпляра. Ранний непрерывный фрагмент того же ряда можно передать через `--seed`. Сравните `last_date`, `bars`, `status` и `remaining` с ожидаемой историей.

Для запроса дневных акций TQBR через MOEX ISS с отдельной базой:

```sh
cargo run --locked -p terminal-daemon -- --store gazp-daily.db --config instances/examples.json --config instances/gazp.daily.json --instance gazp.daily --moex-from 2026-03-01 --moex-through 2026-12-14
```

Укажите законченные даты по Москве. Один запрос ограничен 730 календарными днями и 600 свечами. Этот путь сам формирует идентичность ряда поставщика. Запуск владельца без `--moex-from` и `--series` выбирает синтетические данные. Каталог фьючерсов RFUD в Android не расширяет дневной загрузчик TQBR. Для Finam нужны подтверждённые права и глубина истории конкретного аккаунта. [Планируемые интеграции](planned-integrations.json) не принимаются в `--config`.

## Пример своего расчётного блока

В [compiled.rs](../crates/terminal-graph/tests/compiled.rs) блок `RollingFactory` объявляет типы портов, параметры и бюджет. `Rolling` реализует `Kernel`, `Ring` хранит окно, `RingChange` описывает изменение до фиксации шага. Пример `external_factory_reconfiguration_and_affected_schedules` регистрирует фабрику в `Registry`, подключает вход и проверяет исполнение. Этот модуль находится в интеграционном тесте; подключение нового пакета и клиентских рендеров — отдельная задача AT-05.

```sh
cargo test --locked -p terminal-graph --test compiled external_factory_reconfiguration_and_affected_schedules
python -B TESTS/contracts/test_coverage.py
```

Последняя команда сверяет все ID спецификации, протоколы и ссылки и затем печатает распределение статусов. [Матрица](../docs/COVERAGE.md), [журнал запусков](../docs/VALIDATION.md) и [команды воспроизведения](../TESTS/README.md) показывают, какие результаты получены на синтетических данных и какие — с реальными клиентами.
