# Исходные репозитории и граница работ

Проверено 29.12.2026 UTC через GitHub и копию Terminal с полным доступным Git-историческим графом.

| Репозиторий | Ветка / SHA | Состояние |
|---|---|---|
| `boogy777-lgtm/Terminal` | `main` / `4bf685e399ef9dcd8bd47af69e99f42f7dc6987b` | PR [#4](https://github.com/boogy777-lgtm/Terminal/pull/4) слит, на старте открытых PR нет. Исходный Legacy код не трогаем. |
| `boogy777-lgtm/wealthfolio` | `main` / `e20d9f790649f0e5068ab71e74aa722a671aa266` | [PR #1](https://github.com/boogy777-lgtm/wealthfolio/pull/1) draft, head `6fa31dae15b148ad366b47271dd12b87af64efb2`. Исходный APK был построен по протоколу, но не принят на физическом Android. PR не сливаем. |
| `wealthfolio/wealthfolio` | `main` / `8dbc50b4d2e98a7198d3e7bc01b8a3a04f551443` | Форк отстаёт на 257 коммитов и не имеет собственных коммитов в main. После `e449edb` RND-002 — 14 коммитов, [#3107](https://github.com/wealthfolio/wealthfolio/pull/3107): исправления поведения премии опциона и валюты при смене контракта/маршрута; backend/API/provider/storage без изменений. Это не опционная доска или дополнительный источник данных. |

[Сравнение upstream после RND-002](https://github.com/wealthfolio/wealthfolio/compare/e449edb...8dbc50b4d2e98a7198d3e7bc01b8a3a04f551443) · [форк против upstream](https://github.com/wealthfolio/wealthfolio/compare/main...boogy777-lgtm:main).

В `todo.md` — 112 уникальных узлов, отсутствующих ссылок и циклов нет. Единственный готовый запланированный узел Wealthfolio — TOOLS-DATA (предшественник WF-SPEC D). SWARM-001 B, WF-01 отложен; остальные SWARM и TOOLS-* зависят от ещё не принятых результатов. Не изменять их состояние или граф. RND-001 B, RND-002 V; дополнительный стенд не превращает V в D. Допускаются только независимые исследования вне исходников Wealthfolio и Legacy.

В исходном Terminal `python3 -X utf8 -B TESTS/contracts/test_coverage.py`: 5/5, прежняя матрица 266 требований (120 MET, 127 PART, 16 GAP, 3 EXT) и 110 критериев (84 MET, 14 PART, 10 GAP, 2 EXT). Эта проверка — только матрица Legacy, не испытание WF. PR #4 описывает ранее известный отказ GitHub CI в офлайн-проверке `ferrochart-core` до загрузки зависимостей. Не изменять CI Legacy ради прохождения исследовательской задачи.

Повтор расширенной Python-проверки всех 36 контрактов с локальными Rust 1.100.1 и JDK 21.0.13.1 (временные инструменты вне репозитория) на исходном срезе: 36/36. До подключения инструментов отсутствовали cargo/javac; это были ошибки окружения, повтор прошёл. Полная Android/Legacy сборка не является испытанием TOOLS-DATA и не выполнялась.
