# Android composition root

Целевой стек: Kotlin + Jetpack Compose + UniFFI. Рабочий bootstrap пока находится в [app/](../../app/); root Gradle включает `:app`.

Не создавать параллельный второй Gradle-проект. Перенос в этот каталог выполняется на P0 одним проверяемым изменением вместе с `settings.gradle.kts`, CI, package/signing policy и путями артефактов. Локальный Repository обращается через UniFFI, удалённый — к выбранному владельцу без запуска второго engine.
