# Terminal — Android Hello World

Минимальное нативное Android-приложение на Java. При запуске показывает экран **Hello, World!**.

## Сборка APK

Откройте проект в Android Studio и дождитесь синхронизации Gradle, затем выберите **Build → Build APK(s)**.

Или из корня проекта, если установлен Android SDK и Gradle:

```sh
gradle assembleDebug
```

APK будет создан в `app/build/outputs/apk/debug/app-debug.apk`.

Параметры: `minSdk 23`, `targetSdk 35`, `compileSdk 35`.
