# Где Terminal использует готовый Rust-код

Проверка 15.12.2026, Rust 1.100.1, Windows x64. Выбор опирается на версии из двух lock-файлов Terminal, а не на номер последней публикации. Задача — убрать собственные реализации стандартных операций, сохранив проверяемые правила терминала.

**Результат:** в 11 файлах рабочей логики на 129 строк меньше. Среди всех 222 файлов Rust, включая примеры, фикстуры и новые проверки, — 78 186 → 78 083 строки. Набор внешних пакетов и их версий в обоих lock-файлах сохранился. Для трёх Android ABI совпали также дерево зависимостей `terminal-ffi` и наборы включённых features.

| Задача | Что переиспользуем | Что проверяет Terminal |
|---|---|---|
| `Retry-After` от GitHub | [httpdate 1.0.3](https://docs.rs/httpdate/1.0.3/httpdate/fn.parse_http_date.html), уже используется адаптером Диска | Секунды либо IMF-fixdate, истёкший срок, округление вверх до секунды. Парсер не выбирает политику повторов. |
| Заголовки ответа Desktop | [httparse 1.10.1](https://docs.rs/httparse/1.10.1/httparse/struct.Response.html) из графа GPUI | Локальный адрес, лимит заголовка и тела, один размер, JSON, отмена. Парсер не открывает соединений. |
| Строки чата | [Read::take](https://doc.rust-lang.org/std/io/trait.Read.html#method.take) и [BufRead::read_until](https://doc.rust-lang.org/std/io/trait.BufRead.html#method.read_until) | Ограничение на чтение устанавливается **до** поиска LF. Один добавочный байт отличает допустимую строку с LF от переполнения. Принимаются только объекты с именованными полями. |
| Доставка в GPUI | [async-channel 2.5.0](https://docs.rs/async-channel/2.5.0/async_channel/fn.bounded.html) из графа GPUI, только с `gui` | Входная очередь на 16 кадров. Задача просыпается при получении сообщения и ждёт отдельного подтверждения видимой отрисовки. В режиме проверки один поток пишет квитанции по порядку. Опрос каждые 15 мс убран. |
| Формат журнала свечей | [Serde 1.0.230: remote derive](https://serde.rs/remote-derive.html), [serde_json 1.0.157](https://docs.rs/serde_json/1.0.157/serde_json/) | Варианты качества и финальности описаны рядом с форматом хранения. Сравнение с канонической записью проверяет соответствие полезной нагрузки и метаданных. |
| Поиск старой ревизии | [slice::partition_point](https://doc.rust-lang.org/std/primitive.slice.html#method.partition_point) | Ревизии в одном слоте упорядочены. Для одинакового номера нужно учитывать и предварительную, и подтверждённую запись. |
| Каталоги временных БД | [tempfile 3.27.0](https://docs.rs/tempfile/3.27.0/tempfile/struct.TempDir.html) в тестовых зависимостях | Каталог живёт до закрытия БД и дочерних процессов. Там, где удаление входит в критерий, используется явный `close()`. |
| Восстановление и изоляция графов | [MemoryJournal](../../crates/terminal-storage/src/memory.rs) через `dev-dependencies` | Два вычислителя с разными привязками используют одно хранилище. Отдельная проверка принудительного завершения выполняется на SQLite. |
| Версии зависимостей | [Наследование в Cargo](https://doc.rust-lang.org/cargo/reference/workspaces.html#the-dependencies-table) | В корневом `Cargo.toml` — общие версии и признаки. `arbitrary_precision` для JSON нужен MOEX; `blob` и `limits` для SQLite — архиву. Пакеты по-прежнему явно выбирают свои зависимости. Desktop — самостоятельный workspace. |

## Где замена требует другого решения

- **Даты.** [chrono 0.4.45](https://docs.rs/chrono/0.4.45/chrono/naive/struct.NaiveDate.html) уже применяет MOEX. Для Domain и Application действует [проверка зависимостей](../../TESTS/contracts/core_boundary.py): только стандартная библиотека и собственные типы. Номер дня для недельной группировки и UTC-ключа дневной свечи теперь вычисляет одна функция [gregorian_day](../../crates/terminal-domain/src/lib.rs). Календарная дата сама по себе не определяет торговую сессию или доступность свечи.
- **Деньги и объёмы.** Для оценки замены [Decimal](../../crates/terminal-domain/src/identity.rs) обязательны точный коэффициент `i128` и масштаб до 38. [rust_decimal 1.43.0](https://docs.rs/rust_decimal/1.43.0/rust_decimal/struct.Decimal.html) ограничен 96-битной мантиссой и масштабом 28. Такое преобразование потеряло бы часть допустимых значений.
- **Граф.** [petgraph 0.8.3: toposort](https://docs.rs/petgraph/0.8.3/petgraph/algo/fn.toposort.html) решает задачу сортировки. У Terminal есть ещё детерминированный порядок, явный `Delay`, отдельные расписания триггеров, бюджет памяти и атомарная публикация. При сравнении надо учитывать адаптацию слотов и проверять `candle_profile`, а не только длину сортировки.
- **Индикаторы.** В графе 2 используются [FerroChart 0.8.0 и его потоковое ядро](FerroChart_Audit.md). Различия инициализации EMA, шкал и прогрева проверяются на эталонах. Yata относилась к графу 1.
- **Сетевой клиент.** Для обычных запросов к внешним источникам уже есть `ureq` с `rustls`. В локальном клиенте Desktop важны запрет перенаправлений, отсутствие системного прокси и прерывание чтения в Windows. Поэтому заменён только разбор заголовков. Выигрыш там небольшой: четыре строки и готовая проверка синтаксиса HTTP.

## Воспроизведение

Из корня `terminal/`:

```sh
cargo tree --locked --offline -p terminal-ffi --target aarch64-linux-android --edges normal,build --prefix none --format "{p} {f}"
cargo tree --manifest-path apps/desktop/Cargo.toml --locked --offline --edges normal,build -i httparse
cargo tree --manifest-path apps/desktop/Cargo.toml --locked --offline --edges normal,build -i async-channel
cargo tree --locked --offline -p terminal-runtime --edges normal,build
python -B TESTS/contracts/core_boundary.py
```

Для сравнения версий до и после наследования запустили `cargo tree --locked --offline -p <пакет> --target <цель> --edges normal,build --prefix depth --format "{p} {f}"` для каждого из 19 пакетов и для отдельного Desktop на `x86_64-pc-windows-msvc`, а также для `terminal-ffi` на трёх целях из `rust-toolchain.toml`. В выводе заменяли абсолютный путь корня на `ROOT` и переводили окончания строк в LF. Сравнение сохраняет порядок зависимостей и глубину, включая build-зависимости.

База подсчёта строк — локальный снимок `target/r13-reuse-before` непосредственно перед заменами, уже с разработкой начала раунда 13. Сопоставлены одинаковые пути `*.rs` по числу строк `splitlines()`. Для рабочей логики исключены тесты, примеры, фикстуры `isolation.rs`, `journal_fixture.rs` и встроенные модули `#[cfg(test)] mod tests`. Новые отрицательные проверки учтены в суммарном числе строк. Снимок временный; воспроизводимые проверки поведения перечислены в [TESTS/README.md](../../TESTS/README.md#повторное-использование-rust-библиотек).

Для `httpdate`, `httparse`, `tempfile`, `async-channel`, `serde`, `serde_json` и `chrono` проверены локальные манифесты и контрольные суммы архивов Cargo. Сопоставление с `https://crates.io/api/v1/crates/{name}/{version}`: лицензия MIT или Apache-2.0, `yanked=false`, `checksum` совпадает с `Cargo.lock`. Результаты функциональных проверок — в [VALIDATION.md](../VALIDATION.md).
