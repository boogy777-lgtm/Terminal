# Примеры конфигураций

Файлы показывают проектные контракты спецификации 0.7. Runtime/parser ещё не реализован; это не рабочее подключение и не доказательство доступа к API.

- [providers.yaml](providers.yaml): Finam gRPC, MOEX ISS/FUTOI и отключённый экспериментальный TradingView.
- [recovery.yaml](recovery.yaml): восстановление и разделение текущей готовности/исторической полноты.
- [engine.yaml](engine.yaml): подготовленный план, registry и исходные ограничения памяти стенда.
- [archive.yaml](archive.yaml): отключённый до подключения архив, codec/transfer/index budgets и восстановление.
- [updates.yaml](updates.yaml): выбор репозитория и требования к проверке обновления.

Секретные значения вводятся вне Git. Фактические endpoints, права, интервалы и лимиты проверяются адаптерами; их неизвестные свойства не считаются неограниченными.

- [startup.yaml](startup.yaml): стадии/приоритеты ресурсов и отдельная готовность.
- [positioning.yaml](positioning.yaml): FUTOI family/groups, график и проверяемые признаки.
- [local-ai.yaml](local-ai.yaml): отдельный пакет весов, budgets и deterministic tool/risk boundary.
