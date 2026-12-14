# Провайдеры данных

Общий контракт и критерии: [спецификация, раздел 3.4](../../docs/Trading_Terminal_Specification.md).

| Каталог | ID | Статус |
|---|---|---|
| finam | finam.trade | Требуется реализовать gRPC unary history/snapshots + server streams; REST/WS — дополнительные профили при обоснованной необходимости |
| moex | moex.iss | Требуется реализовать ISS catalog/history/snapshot polling |
| tradingview | tradingview | Условная интеграция; конкретный data contract не выбран |

Адаптеры сообщают фактические права, задержку, finality и coverage. Каталог поставщиков не гарантирует универсальную историю для любого инструмента. Публичная доступность endpoint отдельно от права постоянного хранения/публикации данных.
