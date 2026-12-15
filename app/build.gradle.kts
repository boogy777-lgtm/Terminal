plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
}

val nativeDir = layout.buildDirectory.dir("generated/terminal/jniLibs")
val bindingsDir = layout.buildDirectory.dir("generated/terminal/kotlin")
val ndkRevision = "27.2.12479018"

android {
    namespace = "com.boogy777.terminal"
    compileSdk = 35
    ndkVersion = ndkRevision
    buildToolsVersion = "35.0.0"

    defaultConfig {
        applicationId = "com.boogy777.terminal"
        minSdk = 23
        targetSdk = 35
        versionCode = 17
        versionName = "1.8.1"
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
        ndk { abiFilters += listOf("arm64-v8a", "armeabi-v7a", "x86_64") }
    }
    buildFeatures {
        compose = true
        buildConfig = true
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
        isCoreLibraryDesugaringEnabled = true
    }
    kotlinOptions { jvmTarget = "17" }
    sourceSets["main"].apply {
        jniLibs.srcDir(nativeDir)
        java.srcDir(bindingsDir)
    }
}

dependencies {
    implementation(platform("androidx.compose:compose-bom:2024.12.01"))
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.material:material-icons-core")
    implementation("androidx.activity:activity-compose:1.10.0")
    implementation("androidx.lifecycle:lifecycle-viewmodel-ktx:2.8.7")
    implementation("androidx.lifecycle:lifecycle-runtime-compose:2.8.7")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.9.0")
    implementation("com.squareup.okhttp3:okhttp:4.12.0")
    implementation("net.java.dev.jna:jna:5.17.0@aar")
    coreLibraryDesugaring("com.android.tools:desugar_jdk_libs:2.1.4")
    testImplementation("junit:junit:4.13.2")
    testImplementation("org.json:json:20240303")
    testImplementation("org.jetbrains.kotlinx:kotlinx-coroutines-test:1.9.0")
    androidTestImplementation("androidx.test:runner:1.6.2")
    androidTestImplementation("androidx.test.ext:junit:1.2.1")
    androidTestImplementation(platform("androidx.compose:compose-bom:2024.12.01"))
    androidTestImplementation("androidx.compose.ui:ui-test-junit4")
}

// Use the very library packaged in the APK as the UniFFI schema.
val sdk = androidComponents.sdkComponents.sdkDirectory
val targets = mapOf(
    "arm64-v8a" to "aarch64-linux-android",
    "armeabi-v7a" to "armv7-linux-androideabi",
    "x86_64" to "x86_64-linux-android",
)
val buildRust by tasks.registering {
    inputs.files(rootProject.fileTree("crates") { include("**/*.rs", "**/Cargo.toml") })
    inputs.files(rootProject.files("Cargo.toml", "Cargo.lock", "rust-toolchain.toml"))
    val uniffiConfig = file("uniffi.toml")
    inputs.file(uniffiConfig)
    inputs.property("ndk", ndkRevision)
    inputs.property("targets", targets)
    outputs.dirs(nativeDir, bindingsDir)
    doLast {
        val os = System.getProperty("os.name").lowercase()
        val host = when {
            os.startsWith("windows") -> "windows-x86_64"
            os.startsWith("mac") -> "darwin-x86_64"
            else -> "linux-x86_64"
        }
        val clang = if (os.startsWith("windows")) "clang.exe" else "clang"
        val linker = sdk.get().file("ndk/$ndkRevision/toolchains/llvm/prebuilt/$host/bin/$clang")
        val cargoDir = rootProject.file("target")
        for ((abi, target) in targets) {
            val key = "CARGO_TARGET_" + target.uppercase().replace('-', '_')
            val triple = target.replace("armv7-", "armv7a-")
            exec {
                workingDir(rootDir)
                environment("CARGO_TARGET_DIR", cargoDir)
                environment("${key}_LINKER", linker.asFile)
                environment("${key}_RUSTFLAGS", "-C link-arg=--target=${triple}23 -C link-arg=-Wl,-z,max-page-size=16384")
                commandLine("cargo", "build", "--locked", "--release", "-p", "terminal-ffi", "--target", target)
            }
            copy {
                from(cargoDir.resolve("$target/release/libterminal_ffi.so"))
                into(nativeDir.get().dir(abi))
            }
        }
        exec {
            workingDir(rootDir)
            commandLine(
                "cargo", "run", "--locked", "-p", "terminal-ffi", "--features", "cli",
                "--bin", "uniffi-bindgen", "--", "generate", "--library",
                nativeDir.get().file("arm64-v8a/libterminal_ffi.so").asFile,
                "--config", uniffiConfig,
                "--language", "kotlin", "--out-dir", bindingsDir.get().asFile, "--no-format",
            )
        }
    }
}

tasks.named("preBuild") { dependsOn(buildRust) }
