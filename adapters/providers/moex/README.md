# MOEX ISS adapter

Планируемый адаптер `moex.iss`. Нормативный контракт: MOX-01…04 и PRV-01…08 в [спецификации](../../../docs/Trading_Terminal_Specification.md).

Использует HTTPS/JSON ISS и ограниченный polling. Ключ маппинга включает engine, market, board и SECID. Проверяет metadata, страницы, candleborders, права и задержку. HTTP 200 не доказывает realtime. Локальная агрегация разрешена только при достаточно подробном полном исходном ряде.
