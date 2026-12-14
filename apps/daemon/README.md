# Headless composition root

Планируемый владелец общего Rust runtime без GPU/окна. Один writer обслуживает namespace/store; UI и DSH подключаются через API. Закрытие клиента не останавливает расчёты; завершение самого daemon требует обычного recovery при перезапуске.
