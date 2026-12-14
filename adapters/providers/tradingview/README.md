# TradingView experimental adapter

Проектный статус: `EXPERIMENTAL/ACCESS_UNCONFIRMED`, по умолчанию выключен. Контракт TV-01…05 в [спецификации](../../../docs/Trading_Terminal_Specification.md), точные версии/commits и ограничения — в [аудите трёх библиотек](../../../docs/research/TradingView_Libraries_Audit.md).

`drager/tradingview` (проверены 0.3.0 и 0.4.1), `vnquants/tradingview-rs` (published 0.4.5 и main 0.5.0) и `ihkaru/tradingview-streamer-rs` (manifest 0.1.0) — разные community-клиенты частного браузерного протокола. Они не являются официальным data SDK TradingView или выбранным графическим renderer Terminal.

Для P0 optional quotes рассматривается drager 0.4.1; история/более широкая модель сравниваются отдельно. Выбор требует проверки отсутствующих полей, finality, полного deadline операции, backfill completeness, повторной подписки и lifecycle. Непустая история не означает полную историю; Scanner snapshot не является локальным детерминированным расчётом. Неготовые DataLoader/Source/Kafka слои не включаются в core. Основная связка Finam/MOEX не зависит от успешности этой интеграции.

Каталог не содержит runtime клиента. Авторизация, Android ABI и фактические права/данные пользователя ещё не испытывались.
