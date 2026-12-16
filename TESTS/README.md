# Поведенческая приёмка

## FerroChart

- `cargo test --locked -p terminal-daemon --test indicators --test graph` — сохранённая цепочка против `--step`, метаданные источника и побитовое сравнение потоковой EMA знаковых счётчиков с публичным FerroChart на разрывах.
- `cargo test --locked -p terminal-runtime --test declarative_activation recorded_count_ema` — повторное открытие SQLite, продолжение прогрева и точный исходный большой счётчик.
- `cargo test --locked -p terminal-chart --no-default-features` — весь каталог, именованные выходы, сравнение префиксов, разрывы Supertrend и сдвиги Ichimoku без растеризации.
- `cargo test --locked -p terminal-analytics --test ferro_review --test review` — потоковая EMA против публичного блока на девяти интервалах, коррекция, 16384 исходных бара, граница канала и точный порог объёма.
- `cargo test --locked -p terminal-chart -p terminal-ffi --lib --test chart` и `cargo test --locked -p terminal-daemon --test indicators` — кадр, цвета, границы, экспорт и вызов отдельным процессом.
- `cargo run --release --locked -p terminal-chart --example ferrochart` — 32 замера после прогрева; p50/p95 в нс и запрошенная Rust-память. Для сравнения запускать без конкурирующих сборок. `cursor/16384` — проход по всем значениям, не время кадра.
- Android `DecisionUiTest.historicalLinkMovesChartHitTestingQuoteAndCandleTogether` проверяет SMA20 = 154,50 и две последовательные SMA20 = 145,00 на первой видимой свече, изменение периода, выбор линии и ограничение объёмных блоков. `ChartLoadTest` и `ReadySnapshotTest` ждут актуальное изображение.

## Архитектурные проверки

Из корня: `python -m unittest discover -s TESTS/contracts -p "test_*.py" -v`, затем `python TESTS/contracts/core_boundary.py`.
Для `terminal.context.ferrochart-0.8.0.v2` guard проверяет единственные версии core и indicators, SHA-256 исходного Smooth, отсутствие Yata, рендерера и шрифтов в headless. Эталон: `cargo test --locked -p terminal-analytics --test numerical_contract --test context`. Проверяются дробная шкала ADX/DI, прогрев, период 4096, пропуски, коррекции и крайние цены.
Первый шаг проверяет Compose и создаёт одноразовые проекты Cargo с нарушениями границ. Второй смотрит на фактический граф пакетов из lockfile по всем платформам и feature, включая build-зависимости. Ошибка показывает цепочку до нарушения. При добавлении нового пакета укажите его роль и допустимые зависимости в `ALLOWED`; переносимые библиотеки проходят отдельную проверку. `dev`-зависимости исключены из проверки поставляемого графа. Проверка Kotlin выявляет прямые вызовы и импорты в файлах рендереров, а не произвольные косвенные вызовы.

`cargo metadata` объединяет feature соседних пакетов. Для спорной внешней транзитивной зависимости проверка запрашивает `cargo tree -p <пакет> --target all --all-features --edges normal,build`. В `domain` и `application` разрешена только стандартная библиотека и направление `application → domain`. Для этих пакетов, `graph` и `analytics` проверка исходников выявляет выход за границы пакета, подключения native-кода, `unsafe` и прямой ввод-вывод. В вычислениях (`domain`, `graph`, `analytics`) разрешены длительности, но не чтение часов ОС. В `application` часы нужны для контроля сроков операций. Проверка лексическая, без раскрытия макросов. `test_coverage.py` сверяет матрицу с каждым ID канонической спецификации и проверяет ссылки на доказательства.

После `gradlew assembleDebugAndroidTest` запустите `python TESTS/contracts/android_classes.py` с JDK 17. Проверка читает зависимости скомпилированных Compose-классов и их вложенных обработчиков через `jdeps`, затем сверяет сигнатуры методов JUnit 4 через `javap`. Новый DTO для отображения требует проверки и регистрации в `VIEW_TYPES`. Проверяются прямые зависимости; произвольные рефлексивные вызовы остаются вне анализа.

## Повторное использование Rust-библиотек

[Аудит и правила выбора](../docs/research/Rust_Reuse_Audit.md) описывают границы
парсеров, зависимости и проверку Android. Из корня репозитория:

```sh
cargo test --locked --offline -p terminal-update-github retry_after
cargo test --locked --offline --manifest-path apps/desktop/Cargo.toml --test remote
cargo test --locked --offline -p terminal-domain -p terminal-data
cargo test --locked --offline -p terminal-provider-moex --test protocol_swap
cargo test --locked --offline -p terminal-runtime live_kernel_unwind
cargo test --locked --offline -p terminal-analytics --test external_graph
cargo test --locked --offline -p terminal-daemon --test recovery --test ownership
cargo test --locked --offline -p terminal-ffi -p terminal-storage -p terminal-runtime-api -- --nocapture
```

Для `CandlePartition` используется запись ответа ISS и заданные тестом моменты
доступности. После повторного открытия SQLite сверяются все ревизии, исправленная
история и история на момент запроса. Для отмены `FFI-SLOW` проверяйте возврат
резерва после выхода рабочего потока и отсутствие публикации отменённой работы.

## TradingView: офлайн-сравнение

`terminal-provider-tradingview` подключает `vnquants` явно. Проверка сверяет Cargo.lock, архив crates.io, VCS и исходники, затем сравнивает наборы пакетов и features. Подготовка кеша использует реестр Cargo; котировки синтетические. Из корня, Python 3.12+:

```sh
cargo fetch --locked
cargo info tradingview@0.4.1 --registry crates-io
python TESTS/acceptance/tradingview_clients.py --stage target/tv-proof-abi
cargo fetch --locked --manifest-path target/tv-proof-abi/tradingview-0.4.1/Cargo.toml
```

Для `--stage` нужен новый каталог. Далее сеть не нужна:

```sh
python TESTS/contracts/tradingview_source.py
cargo test --offline --locked -p terminal-provider-tradingview --features vnquants
cargo build --offline --locked --release -p terminal-provider-tradingview --features vnquants --example quote_replay
python TESTS/acceptance/tradingview_clients.py
```

Сравнение добавляет тестовый модуль в отдельную копию `drager` с его собственным lock-файлом для вызова приватных парсеров. Из 5 входов `lp/ch/lp/ch/lp` у `drager` выдача на 3-м и 5-м, отсутствующий объём равен нулю. `quote_replay` проверяется на каждом префиксе: цена и изменение сохраняются независимо, объём и время остаются неизвестными. Вторая проверка выявляет подстановку нулей в повреждённые свечи. Запускать только фильтр `terminal_probe::`.

Для Android повторить `cargo build` выше с `--target <triple>` и выполнить `cargo test --offline --locked --no-run --lib --manifest-path target/tv-proof-abi/tradingview-0.4.1/Cargo.toml --target <triple>` с настройками NDK из `app/build.gradle.kts` (API 23, выравнивание 16 КиБ). На API 35 x86_64 через `adb shell -T` запустить тестовый бинарник с `terminal_probe::` и пример с `qs_demo MOEX:SBER` на [фикстуре](../adapters/providers/tradingview/fixtures/quotes.txt) и префиксах. Для побайтного сравнения перенаправить stdout в файл на устройстве и забрать через `adb pull`: консоль Windows может менять LF на CRLF. Добавление неверной последней строки `~m~1~m~{` к фикстуре должно дать код 1 и пустой stdout.

Для истории на каждом из трёх Android targets с теми же NDK и linker flags:

```sh
cargo test --offline --locked --release -p terminal-provider-tradingview --features vnquants --test vnquants_history --test reconnect --no-run --target <triple>
```

Проверить у обоих файлов из `target/<triple>/release/deps/` заголовок ELF
и выравнивание `PT_LOAD` через `llvm-readelf -h -lW`. На совпадающем ABI
выполнить оба файла с `--test-threads=1` через `adb push`, `chmod 700` и
`adb shell`. Контроль V208–209: SDK оставляет одну из двух конфликтующих строк,
адаптер сохраняет обе для проверки; `Controller` отклоняет конфликтную страницу.
Неизвестная финальность остаётся пропуском, отмена сохраняет cursor.

## Дневная привязка, причина шага и Android-поток владельца

```sh
cargo test --locked --offline -p terminal-graph --test compiled shared_admission
cargo test --locked --offline -p terminal-runtime --test ingress_pressure
```

`shared_admission` сверяет общий предел трёх планов с разными окнами,
буфером повтора и удержанным снимком. `ingress_pressure` внедряет отказы
до записи и после неё, сравнивает курсоры, состояние и очередь тревог
с непрерывным запуском. Счётчик обращений к журналу должен остаться нулевым
для последнего подтверждённого курсора даже после отказа фиксации.

### Покрытие истории и перегрузка

```sh
cargo test --locked --offline -p terminal-provider-moex --test recorded_coverage
cargo test --locked --offline -p terminal-storage --lib -- --nocapture
cargo test --locked --offline -p terminal-ffi --lib capacity -- --nocapture
cargo run --locked --offline --release -p terminal-daemon --example lifecycle
```

Для `RecordedBackfill` тесты используют сохранённый ответ ISS и временную
SQLite. Первая страница фиксирует диапазон и точное расписание. При повторном
открытии каждая страница заново проверяется по порядку, привязке и ревизиям.
`ingested_cursor` считает записанные страницы. `applied_cursor` этого
потребителя подтверждает именно проверенное покрытие, а не прогрев индикаторов.
Неокончательная или пропущенная свеча ниже максимальной даты запрещает `apply`.

План диапазонов, отказ поставщика и согласованность нескольких входов:

```sh
cargo test --locked --offline -p terminal-data --test recovery_plan
cargo test --locked --offline -p terminal-provider-moex --test daily_schedule --test recorded_coverage --test vector_cut
cargo test --locked --offline -p terminal-runtime --test declarative_group --test group_admission
cargo test --locked --offline -p terminal-daemon --bin terminal-daemon recover::tests
```

Внешняя сверка требует прямого HTTPS к публичному ISS. `--offline` здесь
ограничивает только Cargo. Тест сравнивает [два чтения с пересечением](../apps/daemon/README.md#восстановление-группы-по-данным-iss)
с отдельным непрерывным чтением каждого инструмента и независимой формулой
EMA с начальным средним. Сравнение проводится в единицах `10⁻⁴` рубля.

```sh
cargo test --locked --offline -p terminal-daemon --bin terminal-daemon recover::tests::public_group_cut_matches_independent_uninterrupted_reads -- --ignored --exact --nocapture
```

`RecordedPull::step` выполняет не более одного запроса. Для проверки квоты
используется монотонное время от одного начала отсчёта. Вызов `resume` до
срока не сокращает ожидание. `QueueFull` до приёма страницы оставляет её
в памяти владельца. Потеря подтверждения записи требует переоткрытия;
если пропуск уже попал в неизменяемые страницы, требуется новое окно.
Журнал хранит прогресс страниц. Бюджет повторов и срок ожидания действуют
в рамках владельца; после перезапуска источник квоты должен задать срок заново.

Общий адаптер `TESTS/support/pressure_journal.rs` воспроизводит отказ до приёма
и потерю подтверждения после успешной записи. В первом случае повторяют пакет;
во втором переоткрывают владельца и сверяют курсоры. При измерении памяти
различайте `capacity` данных в очереди, занятые байты Rust и рабочий набор процесса.

`RecordedBackfill::follow` открывает журнал текущих поступлений до завершения
догрузки. В заголовке зафиксированы оба расписания и `covered_through` —
последний номер события, уже учтённый историей. При восстановлении читаются
до восьми исторических страниц или 128 текущих событий за запрос. На одно
окно допускаются 4 096 поступлений и 8 МиБ сериализованных данных. Повторные
доставки тоже занимают место. Граница применяется к номерам источника, а не
к локальному порядку записи.

`sqlite_current_buffer_survives_backfill_and_two_barrier_cuts` проверяет
закрытия до 12 и 14 после перезапуска. В тесте задана непрерывная нумерация
поверх снимка ISS. Для реального источника связь нумерации с границей истории
должна быть документирована. Если источник её не даёт, `OverlapResync`
подтверждает только совпадение свечей на пересечении.

`snapshot(through)` делает независимую проверку заданного интервала.
`refresh(through)` обновляет один опубликованный срез и требует монотонной
границы. `published()` возвращает последний проверенный результат вместе с
его границей даже при отказе. Перед использованием проверяйте `status()`:

- `Recovering` — требуется проверка, в том числе после повторного открытия;
- `Backpressure` — сохранить непринятое событие и повторить его;
- `Degraded` — нарушена полнота или проверка, при известном пропуске указан номер;
- `Verified` — подтверждена последовательность до указанной границы.

Пример: после публикации 10 и отказа записи 11 проверка до 11 показывает
пропуск, а читатель по-прежнему видит 10. Успешная запись 11 ещё не означает
восстановления. Повторный `refresh(11)` проверяет весь диапазон и публикует
новое состояние. После перезапуска границу задают заново по данным источника.

Для документированных последовательностей `RecordedCatchUp::refresh_group`
принимает от 1 до 16 пар «владелец и требуемая позиция». В `vector_cut` срез
`(10, 100)` остаётся опубликованным при попытке перейти к `(11, 102)` без
события 101. Проверка повторяется после доставки 101 и открытия SQLite.
Публикация атомарна в памяти при эксклюзивном владении всей группой.

```sh
cargo test --locked --offline -p terminal-graph -p terminal-analytics -p terminal-runtime
cargo test --locked --offline -p terminal-daemon --test daily_identity --test recovery --test activation --test alerts --test forecast_replay
cargo run --locked --offline --release -p terminal-graph --example candle_profile
cargo test --locked --offline -p terminal-graph --test projection
cargo run --locked --offline --release -p terminal-graph --example sparse_profile
cargo test --locked --offline -p terminal-ffi owner_feed -- --nocapture
```

В `sparse_profile` на проход ожидаются 256000 узлов, 768000 записей выходов
и 0 полных обходов для независимых триггеров. Для общего триггера — 2048000
узлов, 6144000 записей и 32000 полных обходов. Сравнивайте одноимённые
профили с одинаковыми контрольными суммами. Обе нагрузки требуют нуля
alloc/realloc после прогрева. Замеры времени выполняйте без параллельной сборки.

`daily_identity` использует одну SQLite и независимые привязки одного тикера.
После поздней вставки и коррекции сравнивайте причину с номером записи журнала,
а не с позицией в пересортированном массиве. Поколение меняется при активации.
В `candle_profile` оба прохода каждого профиля должны совпасть с прямым расчётом
и не выделять память на шаге. Для отдельной проверки публичного ISS:
`cargo test --locked --offline -p terminal-provider-moex --test public_https -- --ignored --nocapture`.
Здесь `--offline` ограничивает Cargo, сам тест обращается к MOEX по HTTPS.

`owner_feed` измеряет сериализованные RustBuffer, а не размер HTTP-ответа.
В Android instrumentation `SnapshotTest` проверяет реконструкцию до `conflate`,
смену курсора и закрытие handle; `OwnerUiTest` проверяет привязку тревог
к снимку, потерю связи и повторную синхронизацию.

## Пресеты, готовность и смена поколений

```sh
cargo test --locked --offline -p terminal-config --test assets --test resolution
cargo test --locked --offline -p terminal-runtime --test declarative_group --test group_admission
cargo test --locked --offline -p terminal-daemon --test group
cargo test --locked --offline -p terminal-runtime --test declarative_activation --test declarative_clocks --test declarative_isolation --test declarative_frames
cargo test --locked --offline -p terminal-application --test frames
cargo run --locked --offline --release -p terminal-runtime --example activation_profile
cargo test --locked --offline -p terminal-daemon --test graph
cargo test --locked -p terminal-config --test documents --test resolution
cargo test --locked -p terminal-runtime --test presets
cargo test --locked -p terminal-daemon --test preset --test activation --test alerts --test forming --test news_replay --test forecast_replay --test analyst
cargo test --locked -p terminal-research --test shared_meta --test jobs
cargo test --locked -p terminal-analytics --test confluence
```

Для [группы](../instances/README.md#группа-дневных-расчётов) проверяются
точный набор зависимостей, отказы подготовки, смена пяти выходов, отдельные
процессы CLI и восстановление SQLite. Сравните `resolution` в изолированной
сборке и в workspace: MOEX использует `serde_json/arbitrary_precision`,
который меняет разбор дробей в промежуточных представлениях Serde.
В `activation_profile` строки `group` показывают фактические пики подготовки,
отдельное резервирование под копию читателя и дополнительные затраты
`RecordedGraph` с `MemoryJournal`. Разность пиков двух запусков не равна
размеру одного объекта. Измеряются запрошенные Rust-аллокации, без RSS и SQLite.

Проверки [активного владельца](../instances/README.md#смена-графа-без-остановки-входного-потока)
сопоставляют EMA200 → EMA233 и откат с полным повтором, включая ошибку
сохранения и потерю ответа после записи. Проверяйте и значения, и поколение,
и последнюю подтверждённую последовательность. В `activation_profile`
сравниваются удерживаемая Rust-память и пик запросов аллокатору. На уже
подготовленном пути `push` + `catch_up` и на переключении ожидается ноль
alloc/realloc. Профиль не измеряет SQLite, сериализацию и память ОС.

В `declarative_frames` календарь задаёт состав ожидаемых закрытий.
`Barrier::close_window` фиксирует время закрытия и допустимое ожидание.
До срока `None` означает, что граф должен сохранить предыдущее состояние.
В опубликованном наборе `aligned` отличает свежий готовый контекст от
просроченного или недоступного; `frame` позволяет показать возраст последнего
подтверждённого значения даже при пропуске.

`graph` запускает один и тот же [CLI](../apps/daemon/README.md) с разными
JSON-графами. Для внешней фабрики `positioning.metrics` используйте пример
из `instances/graphs/`. Сравнивайте `values` в порядке объявленных выходов,
а при ошибке компиляции или входного шага проверяйте пустой stdout.

AT-05: `cargo test --locked --offline -p terminal-ema-spread` проверяет
блок и выбор EMA по периоду. Процессный тест `downstream_ema_spread` проверяет
граф из `instances/graphs/spread.json` до и после прогрева. Установка реальных
котировок для этого сценария не нужна.

Для проверки клиентов экспортируйте стандартную [рабочую область Desktop](../apps/desktop/README.md)
и откройте её на Android. На первой вкладке выберите «Ширина EMA».
Для SBER, `fixture.daily.v1:1`, 260 закрытий по 16.09.2024 включительно,
ширина равна `2778.626452916306` в масштабе 4 (около 0,28 ₽).
Воспроизвести эталон можно в десятичной арифметике: взять среднее первых
`p` закрытий, затем на каждом следующем прибавлять `2 × (close − EMA) / (p + 1)`.
Сравнить абсолютную разность для `p = 21, 50` с допуском `1e-8` до форматирования.
`android_owner.py --desktop` сверяет весь документ после обратного импорта.

Для проверки добавления инструмента из каталога скопируйте
`instances/gazp.daily.json` во временный файл. Замените `id`, `instrument`
и `series_ref` на `sberp.daily`, `SBERP` и `moex.tqbr.sberp.trades`.
Запустите собранный `terminal-daemon` с новой временной БД:

```sh
terminal-daemon --store sample.db --config instances/default.json --config sample.json --instance sberp.daily --moex-from 2026-12-01 --moex-through 2026-12-14
```

Для второго запуска замените оба параметра дат на `--series` с точным
`data.series` из первого ответа. Сравните stdout побайтно. Для отдельной
проверки публичных контрактов создайте временный библиотечный crate вне
основного workspace с пятью path-зависимостями из `crates/` и
`adapters/providers/`, соответствующими следующим импортам, и выполните
`cargo check --offline`. Здесь проверяется типизация, сетевых вызовов нет.

```rust
use terminal_analytics::positioning_graph::PositionFactory;
use terminal_data::provider::{MarketDataProvider, ProviderError, ProviderRegistry, ReadTransport};
use terminal_graph::{CompileError, DelayFactory, EmaFactory, Registry};
use terminal_provider_finam::Finam;
use terminal_provider_moex::Moex;

fn register_provider(registry: &mut ProviderRegistry, provider: impl MarketDataProvider + 'static)
    -> Result<(), ProviderError>
{
    registry.register(Box::new(provider))
}

pub fn providers<T: ReadTransport + 'static>(
    registry: &mut ProviderRegistry, moex: Moex<T>, finam: Finam<T>,
) -> Result<(), ProviderError> {
    register_provider(registry, moex)?;
    register_provider(registry, finam)
}

pub fn factories(registry: &mut Registry) -> Result<(), CompileError> {
    registry.register(EmaFactory)?;
    registry.register(DelayFactory)?;
    registry.register(PositionFactory)
}
```

`presets` сверяет 45 и 16 EMA с расчётом клиентов, проверяет границу подтверждения Fibonacci, изоляцию экземпляров и отказ от частичной публикации. `preset` запускает [CLI](../apps/daemon/README.md) и проверяет месячную EMA 200 на 60, 199 и 210 наблюдениях. `activation` отдельно проверяет реальный журнал SQLite, общую публикацию, прогрев EMA 233 и сохранённые тревоги после перезапуска. Данные синтетические.

## Позиции участников MOEX (AT-92, AT-93)

```sh
cargo test --locked --offline -p terminal-daemon --test futoi_contract
cargo test --locked --offline -p terminal-provider-moex -p terminal-analytics -p terminal-domain --lib
```

Первая команда проводит опубликованный пример через декодирование, историю и расчёт на границе доступности. Вторая проверяет перестановку полей, точность, лимиты, повторные запросы и неполные группы.

Для внешней сверки выполните [команду `positioning`](../apps/daemon/README.md#moex-futoi), сравните `retained_rows` с суммой отдельных дневных ответов и проверьте `net` обеих групп. Для `Si` за 09.01.2026 сравните `missing_session_dates` и сессионную дату последней пары с ответом ISS. При уменьшении `--max-age-seconds` до 60 ожидаются `stale` и обе группы `null`. Данные публичного архива могут пересматриваться.

## Маршруты, исследования и восстановление доставки

```sh
cargo test --locked -p terminal-data --test identity_routes --test capabilities --test sessions --test data
cargo test --locked -p terminal-research -p terminal-analytics
cargo run --quiet --locked -p terminal-research --example research_report
cargo test --locked -p terminal-graph --test compiled --test faults --test regions --test identity
cargo test --locked -p terminal-daemon --test alerts --test activation --test outbox_delivery --test process --test local_agent
cargo test --locked -p terminal-ffi --lib subscriptions -- --nocapture
```

Для маршрутов тесты используют шесть классов инструментов и имитируют ответы канала, включая неполную выдачу с успешной последней страницей. `sessions` подаёт независимые UTC-границы 23- и 25-часового дня и короткой сессии. `data` сверяет непрерывный ряд с догонкой до подтверждённого курсора. При совпадении только перекрывающихся баров `OverlapOnly` не подтверждает полноту событий. В `terminal-config --test documents` проверяется, что [реестр планируемых интеграций](../instances/planned-integrations.json) нельзя выполнить как конфигурацию.

Отчёт `research_report` показывает целевой ряд, лаг, горизонт, интервалы обучения, калибровки и оценки, исключённые пересечения, Brier и log loss относительно базовой модели. Смотрите также четыре отрицательных контроля в конце. Результаты относятся к синтетическим рядам.

`outbox_delivery` сам запускает вспомогательный тест в дочернем процессе и останавливает его с двух сторон отправки. Отдельная SQLite получателя позволяет отличить повторную попытку от повторного эффекта. Отмеченный `ignored` вспомогательный тест не надо запускать вручную.

## Скачок цены до закрытия свечи

`forming` проверяет перезапуск с предварительной свечой. До окончательного закрытия она остаётся в своём потоке и не влияет на EMA. `news_replay` воспроизводит записанный результат по квитанции, позиции журнала и моменту доступности. `shared_meta` меняет общий фактор для золота и USD/JPY, `confluence` сверяет происхождение уровней. Это детерминированные проверки без подключения поставщика или вызова модели LLM.

```sh
cargo test --locked -p terminal-daemon --test intrabar
cargo run --locked --release -p terminal-daemon --example intrabar
```

Для воспроизведения запустите пример отдельно от других профилей. Для каждого из 128 наблюдений проверяется работа параллельного аналитического потока, запись события в SQLite и переход `NORMAL → SHOCK` до конца синтетического дня. Измеряется время от готового нормализованного входа до результата `Intrabar::apply`. Время поставщика, показа уведомления и UI в этот замер не входит. `acknowledge()` меняет состояние квитирования в памяти; выход из тревоги требует последующих наблюдений.

## Межпроцессная проверка

```sh
cargo build --locked -p terminal-daemon
python TESTS/acceptance/interrupted_projection.py
npm ci --ignore-scripts --prefix adapters/dsh-host
python TESTS/acceptance/dsh_daemon.py
```

На Windows перед проверками GPUI выполните `cargo build --manifest-path apps/desktop/Cargo.toml --locked --features gui`.
Сделайте это после тестов `--no-default-features`: оба профиля записывают один `target/debug/terminal-desktop.exe`.
`python -B TESTS/acceptance/dsh_navigation.py` проверяет передачу `ui_open` через
закреплённый DSH, права, повтор, отсутствие клиента, точную квитанцию отрисовки
и продолжение чтения после обрыва. Для сравнения снимков и проверки работы
демона после закрытия клиентов выполните `python -B TESTS/acceptance/dsh_daemon.py --desktop`.

Для проверки потока чата и отрисовки на Windows после сборки GPUI (PowerShell):

```powershell
npm --prefix adapters/dsh-host run check
npm --prefix adapters/dsh-host test
$env:TERMINAL_DSH_CHAT_DESKTOP = (Resolve-Path apps/desktop/target/debug/terminal-desktop.exe).Path
try { npm --prefix adapters/dsh-host run test:dsh } finally { Remove-Item Env:TERMINAL_DSH_CHAT_DESKTOP }
```

Проверка использует две одновременные Session настоящего DSH и локальный имитатор
поставщика модели. Финальный ответ задерживается до квитанции отрисовки первого
текста ассистента. Без переменной окружения проверяется только протокол.

На тестовом устройстве с Android 7+ и установленными debug APK приложения и тестов: `python TESTS/acceptance/android_owner.py -s SERIAL`. Параметр `--adb` принимает путь к `adb`. Проверка открывает временный проброс порта, запускает реальный сервер, разрывает соединение и запускает нового владельца той же временной БД с другими периодами EMA. Android должен показать устаревший снимок и заменить его после подключения.

AT-59: на тестовом эмуляторе API 24+ с предыдущей debug-версией и тем же ключом соберите оба новых APK (`assembleDebug assembleDebugAndroidTest`) и `terminal-daemon`. Выполните `python -B TESTS/acceptance/android_upgrade.py --adb <adb.exe> -s SERIAL`. Скрипт обновляет оба APK через `install -r` и сверяет установленные байты. Для проверки несовместимости тестовый HTTP-сервер возвращает закреплённый ответ реального владельца, меняя только версию `1 → 2 → 1`. Сам владелец продолжает принимать демосвечи. Проверяются возраст снимка, восстановление связи, продвижение курсора, схема, все исходные записи SQLite и тревоги после перезапуска. Для повторного прогона нужен эмулятор с более старой версией.

С собранным Desktop добавьте `--desktop` для обратной проверки профиля. `WorkspaceTest` импортирует экспорт Desktop, открывает вкладку «Сравнение», проверяет график и недоступный виджет. Скрипт получает экспортированные приложением байты, запускает Desktop с временным `LOCALAPPDATA` и сверяет документ после обратного импорта.

Для AT-37/42/48 запустите `python TESTS/acceptance/android_lifecycle.py --adb <adb.exe> -s SERIAL` на **тестовом устройстве с непустым списком в режиме «Демо»**. Скрипт намеренно завершает процесс Terminal через `am force-stop`. Он проверяет новый PID, выбор, дневной курсор и повторный расчёт. Пока Android остановлен, демон должен записать новое пересечение EMA 21. Второй запуск владельца открывает ту же временную SQLite. Клиент сверяет тревогу до и после ухода в фон; повторное чтение проверяет, что просмотр не удалил её из очереди. Нужен Python 3.11+ и один транспорт ADB на устройство: на Android 7 дублирующие подключения могут помешать `reverse`.

Первый прогон `DailyCatchUpTest` моделирует 24 часа между 4 и 5 марта 2026 года. Сдвинуты время записи временной БД и дата среза. Остановка процесса настоящая. Восстанавливаются 359 дневных свечей SBER, до ответа источника виден возраст. После загрузки 360 свечей проверяются все точки, пять EMA и дневной разбор против непрерывного расчёта, включая совпадение сохранённых входов. Регионов в этом профиле два: стек EMA и разбор. Лимиты `DailyStore`: 16 пар инструмент/источник, 16 384 бара на пару, 16 МиБ на файл БД.

Для отдельного профиля NFR-02 выполните `adb -s SERIAL shell am instrument -w -r -e class com.boogy777.terminal.ReadySnapshotTest com.boogy777.terminal.test/androidx.test.runner.AndroidJUnitRunner`. В `ready_snapshot_profile` включены 32 интервала после восьми прогревов, p50/p95/p99 и результат сравнения p95 с 250 мс. Переключается основной ряд SBER/GAZP, GAZP остаётся на второй панели. Время заканчивается после двух подтверждённых отрисовок конкретной пары в Compose, до вывода дисплеем.

Локальные цели NFR-06 для изолированного API 35 x86_64, debug: до 3 с от создания репозитория в открытой Activity до первой отрисовки «Обзора» с кешем, до 2 с от разблокировки демоисточника до отрисовки сверенного разбора. В выводе `Daily catch-up` время в мкс, `cached_db_bytes` — размер SQLite до запуска чтения. `source_to_draw_us` включает `backfill_us` и `recompute_us`; время намеренной паузы и проверок интерфейса исключено. Это отдельные замеры от холодного запуска процесса, сетевой задержки и p95 переключения готовых графиков.

Для AT-36/84: `python TESTS/performance/client_profiles.py --adb <adb.exe> -s SERIAL` (Windows с интерактивным рабочим столом, Python 3.11+, оконная debug-сборка Desktop и установленные debug APK). Стенд: 1 синтетический ряд SBER, 260 дневных свечей, два связанных графика, EMA 9/21/50 и 100/200, 8 прогревочных и 31 измеряемый интервал. Внешней сети, исследований и LLM в измеряемом контуре нет. Результат — JSON с описанием среды, перцентилями, скоростью обновления и памятью процессов. Интервалы GPUI и завершение пар отрисовок Compose имеют разные границы; это не замер вывода на дисплей или задержки биржи.

Проверки памяти запускайте по отдельности: `cargo run --locked --release -p terminal-graph --example candle_profile` и `cargo run --locked --release -p terminal-daemon --example lifecycle`. Лимиты и состав нагрузки заданы в примерах, счётчик Rust находится в `TESTS/performance/meter.rs`.

AT-82: `python -B TESTS/performance/history_profiles.py` на Windows x64 собирает release-примеры и запускает каждый размер в новом процессе. Выбор одного профиля: `--profile backfill` или `--profile archive`. Лимиты этого стенда: 64 МиБ пикового рабочего набора и 16 МиБ прироста к 1×. Включена память SQLite. На других ОС используйте `cargo run --release --locked -p terminal-storage --example backfill_profile` и `cargo run --release --locked -p terminal-archive-yandex --example archive_profile` для проверки контрольных сумм, лимитов Rust и отмены. Архив использует временный каталог, 100 страниц по 32 сегмента, около 410 МБ полезных данных. Показатели не включают сетевой обмен с Диском.

AT-70/73: `cargo test --locked -p terminal-archive-yandex --test cold_recovery --test archive`. Проверяются холодное чтение с последующей догрузкой суток, сохранение привязок к исходным сегментам и запрет вытеснения при закреплении или потере удалённой копии.

AT-71: `cargo test --locked -p terminal-daemon --test forecast_replay`. Проверка `archived_close_revision_recomputes_without_rewriting_observed_forecast` передаёт исправленное закрытие из нового сегмента прежнему ряду OHLCV и сравнивает обе ревизии прогноза после перезапуска.

NFR-10: `python -B TESTS/performance/history_profiles.py --profile overlap` запускает архив 10×, импорт 100× и детектор внутрисвечного скачка с вычислительной нагрузкой. У каждого процесса своя БД. Счётчики Windows должны показать минимум 1 МиБ записи у каждого фонового процесса за время работы детектора. Профиль проверяет конкуренцию за ресурсы одного компьютера.

Для Windows с собранным [GPUI](../apps/desktop/README.md) добавьте `--desktop` к последней команде. Она сравнит локальные расчёты и квитанцию окна GPUI со снимком владельца, файлом Android и ответом реального DSH. Модель в проверке локальная тестовая. Ключ внешнего сервиса не нужен. Ручной сетевой тест публичной истории: `cargo test --locked -p terminal-provider-moex -- --ignored`.

## Локальный агент и ресурсы

```text
cargo test --locked -p terminal-daemon --test risk_owner --test local_agent
cargo test --locked -p terminal-runtime --test loads --test inference
cargo test --locked -p terminal-update -p terminal-update-github
```

`risk_owner` открывает SQLite в отдельных процессах. Для ручной проверки есть [пример CLI](../apps/daemon/README.md#локальная-оценка-риска). `local_agent` проверяет выбор из разрешённых сценариев, отказ после смены снимка, полномочий или политики и повтор по ключу. В журнале сохраняются версии, digest пакета, ссылки и исход, без текста новости или ответа модели.

`loads` моделирует управляемые часы, конкуренцию по четырём ресурсам и отказ зависимости. Запустив работу из `Scheduler::dispatch`, владелец вызывает `complete` после фактической остановки worker. Публиковать результат можно только при `Completion::Publish`. Память уже опубликованных данных учитывается отдельно.

`inference` и `local_agent` используют блокирующий Rust backend с каналами. Во время отмены проверяются живой буфер, занятый бюджет, немедленный отказ повторного запуска, доступность расчёта риска и независимая доставка свечей и тревог. Числа этого стенда не измеряют скорость или память llama.cpp. Промышленный GGUF, его лицензию, точность предложений и фактический расход RAM на телефоне предстоит проверить отдельно.

`weights` проверяет полное чтение с хешированием, повтор после открытия `.part`, HTTP Range/If-Range, изменения ETag и прерывания. Идентификатор GitHub asset, размер и SHA-256 предоставляет доверенный каталог. Тесты используют временный каталог и локальные HTTP-ответы.

## Android 1.8: позиции участников

`cargo test --locked -p terminal-research --test positioning` проверяет `H-FUTOI-Positioning-v1` на синтетической истории: изменение нетто одной группы к моменту решения сопоставлено с последующим ценовым интервалом. Запоздалое получение, разрывы, конфликты и исправления не создают знания задним числом. `cargo test --locked -p terminal-daemon --test forecast_replay` проверяет запрет публикации этой гипотезы в рабочем прогнозе.

`gradlew.bat :app:testDebugUnitTest :app:assembleDebug :app:assembleDebugAndroidTest :app:lintDebug` и `python -B TESTS/contracts/android_classes.py`. На тестовом эмуляторе API 35 установите оба debug APK через `adb install -r -t`. Полный `connectedDebugAndroidTest` использует автономную пару с теми же итоговыми счётчиками Si, что и публичная страница. Для проверки самой страницы из Android выполните:

```sh
adb shell am instrument -w -e publicFutoi true -e class com.boogy777.terminal.PositionReviewTest com.boogy777.terminal.test/androidx.test.runner.AndroidJUnitRunner
```

Для 09.01.2026 ожидаются 174 годные пары и один пропуск. У вечерних наблюдений дата сессии 12.01.2026. Проверяются точные позиции, разные единицы, давность, переход к началу истории и барьер полученного времени. `DecisionUiTest.positioningFollowsTheFutureAndNeverReplacesThePriceSeries` проверяет смену Si → RI → акция через рабочий экран.

Для контрольного снимка теста `DecisionUiTest#positioningFollowsTheFutureAndNeverReplacesThePriceSeries` передайте `-e positionPreview true`. PNG из демонстрационного режима сохраняется в `cache/position-demo.png` в песочнице тестового приложения.

## Android 1.7: интервалы, личные списки и разбор истории

Из корня репозитория в [окружении сборки](../README.md#сборка-android):

- `python TESTS/contracts/core_boundary.py` — контроль прямых и транзитивных зависимостей Domain и Application для всех платформ (включая build-зависимости).
- `cargo test --workspace --locked` — календарь, порядок, границы цен и размера пакета, целостность OHLCV, прогрев EMA, изменение за день и ошибки UniFFI. Тесты находятся в `crates/*/tests`.
- `gradlew.bat testDebugUnitTest assembleDebug` (Linux: `bash gradlew testDebugUnitTest assembleDebug`) — адаптер ISS, каталог, поиск, восстановление списка, деморяды, отмена, сбои и смена источника в `app/src/test`, затем упаковка APK.
- `gradlew.bat connectedDebugAndroidTest` — на тестовом эмуляторе выполнить `MultiscaleTest` с упакованной библиотекой Rust, `DecisionUiTest` и `WatchlistUiTest`. Проверяются 45 EMA, общее дневное состояние, граница интервала, точность счётчика, прогрев, связь событий со свечами после усечения истории, переход к дате вне последнего окна графика, доступность пяти разделов, сохранение темы и черновика при пересоздании Activity, добавление из поиска и снятие подтверждения при сбое обновления.

Переходы по времени: `DecisionUiTest#selectedIntervalDrivesNativeReviewsAndSurvivesRecreation` проверяет реальный путь через Rust и Compose. В «Сценариях» выберите 15м → «Показать на графике» → «События» → «Календарь». Коснитесь третьей с конца свечи, пересоздайте Activity и сверьте дату **и минуту** в карточке. «Назад» возвращает к календарю. В «Мои инструменты → Все» показан интервал 1Д.

Проверка на чистом эмуляторе:

1. Установить debug APK и открыть Terminal без сети. Ожидается «ДЕМО», обзор SBER и список акций. Сверить уровни в обзоре и сценариях, раскрыть альтернативу, проверить «История» и «Объяснить». Из события открыть график — дата и цена свечи должны совпасть.
2. Выбрать GAZP, закрепить звёздочкой, открыть «График → Матрица EMA». После загрузки выбрать 15м, через легенду переключить EMA 200. Коснуться свечи, проверить время, OHLC, EMA и объём. Изменить масштаб двумя пальцами и переместить график. Касание правой шкалы цен должно вернуть последние свечи и убрать курсор.
3. Принудительно остановить приложение, открыть снова. Проверить акцию, избранное, период и EMA.
4. Выбрать «Московская биржа». До получения ответа синтетические значения должны исчезнуть. Ошибка сети должна быть видна. При доступном ISS сравнить дату и цены с TQBR за ту же сессию (не за текущий московский день). Открыть матрицу, сменить бумагу во время загрузки. У инструмента с короткой месячной историей проверить видимый прогрев EMA 200.
5. Вернуться в «Демо», развернуть окно до ширины 760 dp или более. Список и график должны располагаться рядом.
6. В «Ещё» сменить тему и проверить все пять разделов, включая матрицу, диалоги и шкалы графика. После перезапуска выбранное оформление должно сохраниться. При отсутствии сети в MOEX должны быть доступны смена источника и повтор запроса, без подтверждения сценариев по прежним данным.
7. В «События → Календарь» пять раз нажать «Раньше» и выбрать первый день. Проверить метку курсора, цену в шапке, дату и закрытие во вкладке «Свеча». «Назад» возвращает к той же странице календаря. Проверить «Рынок → Мои инструменты → Все», отфильтровать всплески объёма и открыть свечу другого тикера. После возврата должны сохраниться «Все · 9» и фильтр объёма.
8. На дневном ряду взять 20 свечей перед последней. Сверить минимум L и максимум H с «Объяснить». Для закрытия C внутри диапазона проверить обе границы в «Сценариях»: показаны `100 × (L − C) / C` и `100 × (H − C) / C`. За границей подтверждается только соответствующая сторона. При равенстве границе выход не подтверждён.

Проверка поиска и добавления (`WatchlistUiTest` и вручную):

1. Обновить 1.3 без очистки данных. Ожидается прежний тикер, избранное и девять стартовых акций в «Основном». В «Демо» без сети через ☰ создать список, ввести имя и открыть «+ Добавить инструменты». В фильтре «Акции» найти «Аэрофлот», отметить AFLT. Переключить фильтр на «Фьючерсы», найти `siz6` и отметить `SiZ6`. В «Все» найти `RU0009029557` и отметить SBERP. Число выбранных — 3.
2. Добавить отмеченные строки в черновик. Пересоздать экран, переставить инструменты за левую ручку, сохранить и открыть список в «Обзоре». Перезапустить приложение. Проверить имя, состав, порядок, выбранный инструмент и «События → Мои инструменты → Все · 3». Звезда в «Обзоре» закрепляет строку, снятие звезды возвращает её на прежнее место.
3. Через лупу найти участника активного списка. Проверить галочку и невозможность повтора. Отметить ещё один инструмент, выбрать другой список назначения и добавить. Проверить, что котировки активного списка и выбранный тикер не изменились. Повторить при высоте области поиска 285 dp, с экранной клавиатурой и после изменения размеров окна.
4. В ☰ → ⋯ → «Редактировать» переименовать список, убрать активный инструмент. Сохранить: выбран первый оставшийся. Проверить отказ от изменений, сохранение пустого списка, его восстановление и удаление с подтверждением. При удалении последнего списка остаётся пустой «Основной».
5. Переключиться на MOEX. Сверить закрытия и диапазон предыдущих 20 свечей с `candles.json` за одну дату для TQBR (AFLT) и RFUD (доступный контракт). При недоступности ISS проверить встроенный справочник и отсутствие подмены котировок синтетическими рядами.

Для сверки матрицы ISS возьмите дату из меню источника. Используйте `candles.json` доски TQBR с интервалами `31`, `7`, `24`, `60`, `1`, оконными границами из [README](../README.md) и постраничной выборкой до пустого ответа. Для производных рядов возьмите последнее закрытие в каждом непустом интервале от московской полуночи. Сравните с независимым расчётом: среднее первых N закрытий, затем `EMA = (2 × close + (N − 1) × EMA) / (N + 1)` до конца ряда, до ограничения выдачи. Допуск отображения — 0,00005 ₽. Если закрытий меньше N, ожидается «Прогрев».

Тестовые данные синтетические. Проверки этого среза не заменяют [сквозные сценарии AT-01…87](../docs/Trading_Terminal_Specification.md).
