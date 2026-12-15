# Схемы контрактов

Схемы используют JSON Schema Draft 2020-12. Разрешайте относительные `$ref` от файла схемы. Несовместимому изменению нужны новая версия и политика миграции.

| Документ | Схема |
|---|---|
| Итоговый набор `tit/v1`, минимум один экземпляр | [instance.v1.json](instance.v1.json) |
| Один из файлов `--config`, включая библиотеку с `instances: []` | [config-fragment.v1.json](config-fragment.v1.json) |
| Шаблон и слои настроек | [template.v1.json](template.v1.json) |
| Вкладки, привязки и список инструментов | [workspace.v1.json](workspace.v1.json) |
| Корень архива и страницы каталога | [archive-manifest.v1.json](archive-manifest.v1.json), [archive-index.v1.json](archive-index.v1.json) |
| Манифест поставки | [update-manifest.v1.json](update-manifest.v1.json) |

Структурная проверка не разрешает ссылки между файлами. [Команда `preset`](../instances/README.md) проверяет полный набор: версии, хеши, ссылки, операции и параметры. YAML из `configs/examples/` остаётся описанием проектных настроек.
