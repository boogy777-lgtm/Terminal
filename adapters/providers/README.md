# Провайдеры данных

Общий контракт и критерии: [спецификация, раздел 3.4](../../docs/Trading_Terminal_Specification.md).

| Каталог | ID | Статус |
|---|---|---|
| finam | finam.trade | Есть парсер REST Bars и пагинация на тестовых ответах. Приоритетный сценарий gRPC unary и streams [зафиксирован в плане](../../docs/ROADMAP.md) |
| moex | moex.iss | HTTPS-история TQBR через `daily_tqbr` и [daemon](../../apps/daemon/README.md); Android также загружает каталог TQBR/RFUD и свечи |
| moex | participant_positions / futoi | Позиции по семейству фьючерсов. У публичного ISS задержка 15 дней; права на ALGOPACK проверяются отдельно |
| tradingview | tradingview | Условная интеграция; конкретный data contract не выбран |

Адаптеры сообщают фактические права, задержку, finality и coverage. Каталог поставщиков не гарантирует универсальную историю для любого инструмента. Публичная доступность endpoint отдельно от права постоянного хранения/публикации данных.
