# Finam Trade API adapter

Планируемый приоритетный адаптер `finam.trade`. Контракт FIN-01…07 и PRV-01…08 — в [спецификации](../../../docs/Trading_Terminal_Specification.md). Исследование SDK, транспорта и версий — в [аудите](../../../docs/research/Finam_MOEX_Positioning_Audit.md).

Основной проектный профиль — `grpc_unary_and_streams`: `Bars` для истории и восстановления, server streams для текущих данных, общий TLS/HTTP2 Channel. Для общего Rust-ядра предлагается клиент Terminal, сгенерированный tonic/prost из официальных proto Finam release 2.26.0. Это не официальный Rust SDK: такого SDK в проверенном репозитории нет. Официальные Python/Node/Kotlin SDK используются как источники контрактов и поведения; Kotlin JVM SDK не объявляется проверенным Android-клиентом.

AuthService получает credentials в сообщении без authorization metadata; market RPC получают текущий raw token. Session adapter ведёт renewal и права/сроки из TokenDetails. Provider coordinator отвечает за лимиты по методам, ограниченные повторы, восстановление подписок и gap repair. `is_data_snapshot` не закрывает свечу; `SubscribeBarsResponse` содержит список bars.

Generated DTO, TLS и SDK не выходят за инфраструктурную границу. Внутренние события имеют проверенные единицы, finality и происхождение. История имеет ограниченную глубину; прогрев/checkpoint проверяются до готовности. Счёт пользователя не подключён, target build и live API probe остаются P0-задачами. [Пример конфигурации](../../../configs/examples/providers.yaml) не является работающим клиентом.
