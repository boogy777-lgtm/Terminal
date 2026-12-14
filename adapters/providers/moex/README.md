# MOEX ISS and FUTOI adapter

Планируемый адаптер `moex.iss`: MOX-01…05, POS-01…07 и PRV-01…08 в [спецификации](../../../docs/Trading_Terminal_Specification.md). [Аудит первичных контрактов](../../../docs/research/Finam_MOEX_Positioning_Audit.md) и [пример positioning](../../../configs/examples/positioning.yaml).

Для цены/справочника используется HTTPS/JSON ISS, engine/market/board/SECID и проверяемые metadata/pages/candleborders. FUTOI является отдельным dataset с собственными credentials, entitlement и доступностью: authorized apim обновляется каждые 5 минут; unauthorized iss имеет задержку 15 дней. Finam account не даёт автоматически этот доступ.

FUTOI агрегирует все активные серии семейства фьючерсов. Нормализуются 13 колонок, signed short, int64, лица и контракты, время сделки/публикации/сессии и реальная доступность. Предел 1000 строк требует разбиения диапазонов или PARTIAL; неподтверждённый `start` не применяется. График связывает явно выбранную ценовую серию с семейством, показывает long/short/net/число лиц, качество и задержку. Рыночные позиции FIZ/YUR не подменяют портфель пользователя и не являются автоматическим торговым решением.

Runtime и live-график ещё не реализованы. Наблюдавшийся 503 при внешней проверке endpoint не доказывает отсутствие доступа у пользователя.
