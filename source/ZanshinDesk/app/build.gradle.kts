plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
    id("org.jetbrains.kotlin.plugin.serialization")
}

fun configValue(name: String, default: String = ""): String =
    ((project.findProperty(name) as String?) ?: System.getenv(name))
        ?.takeIf { it.isNotBlank() } ?: default

fun quoted(value: String): String =
    "\"" + value.replace("\\", "\\\\").replace("\"", "\\\"") + "\""

android {
    namespace = "com.zanshin.desk"
    compileSdk = 35
    defaultConfig {
        applicationId = "com.zanshin.desk"
        minSdk = 26
        targetSdk = 35
        versionCode = 11
        versionName = "0.8.2"

        // ZANSHIN_BACKEND_URL and ZANSHIN_GOOGLE_WEB_CLIENT_ID can be supplied through
        // Gradle properties (-P...) or environment variables. They are not secrets.
        // Yandex/GitHub client secrets and SMTP credentials are NEVER part of the APK:
        // OAuth and email codes are handled only by the backend.
        val backendUrl = configValue("ZANSHIN_BACKEND_URL", "http://10.0.2.2:8080").trim().trimEnd('/')
        val googleWebClientId = configValue("ZANSHIN_GOOGLE_WEB_CLIENT_ID").trim()
        buildConfigField("String", "BACKEND_BASE_URL", quoted(backendUrl))
        buildConfigField("String", "GOOGLE_WEB_CLIENT_ID", quoted(googleWebClientId))
        manifestPlaceholders["usesCleartextTraffic"] = "false"
    }
    buildFeatures { compose = true; buildConfig = true }
    buildTypes {
        debug {
            // Debug APK may talk to a local http:// backend (for example 10.0.2.2:8080).
            manifestPlaceholders["usesCleartextTraffic"] = "true"
        }
        release {
            isMinifyEnabled = false
            manifestPlaceholders["usesCleartextTraffic"] = "false"
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions { jvmTarget = "17" }
}

dependencies {
    implementation(platform("androidx.compose:compose-bom:2024.12.01"))
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.material:material-icons-core")
    implementation("androidx.lifecycle:lifecycle-viewmodel-compose:2.8.7")
    implementation("androidx.lifecycle:lifecycle-runtime-compose:2.8.7")
    implementation("androidx.activity:activity-compose:1.9.3")

    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.9.0")
    implementation("org.jetbrains.kotlinx:kotlinx-serialization-json:1.7.3")
    implementation("com.squareup.okhttp3:okhttp:4.12.0")

    // WebRTC (H.264/VP8/Hardware MediaCodec) для трансляции экрана Windows Host.
    implementation("io.github.webrtc-sdk:android:137.7151.05")

    // OAuth 2.0 (Яндекс ID, GitHub) открывается в системном браузере через Custom Tabs.
    // Встроенный WebView не используется.
    implementation("androidx.browser:browser:1.8.0")

    // Official Google Sign-In flow: Credential Manager + Google ID (ID token).
    // Оставлен как дополнительный совместимый способ входа для существующих аккаунтов.
    implementation("androidx.credentials:credentials:1.3.0")
    implementation("androidx.credentials:credentials-play-services-auth:1.3.0")
    implementation("com.google.android.libraries.identity.googleid:googleid:1.1.0")

    // Session tokens are encrypted at rest with an Android Keystore master key.
    implementation("androidx.security:security-crypto:1.1.0-alpha06")

    testImplementation("junit:junit:4.13.2")
    testImplementation("com.squareup.okhttp3:mockwebserver:4.12.0")
    testImplementation("com.squareup.okhttp3:okhttp-tls:4.12.0")
}
