plugins {
    id("com.android.application") version "8.13.1"
    id("org.jetbrains.kotlin.android") version "2.2.21"
    id("org.jetbrains.kotlin.plugin.compose") version "2.2.21"
}

android {
    namespace = "app.rill.viewer"
    compileSdk = 36

    defaultConfig {
        applicationId = "app.rill.viewer"
        minSdk = 26
        targetSdk = 35
        versionCode = 16
        versionName = "0.2.14"
    }

    val releaseKeystore = providers.environmentVariable("RILL_ANDROID_KEYSTORE")
    if (releaseKeystore.isPresent) {
        signingConfigs.create("githubRelease") {
            storeFile = file(releaseKeystore.get())
            storePassword = providers.environmentVariable("RILL_ANDROID_STORE_PASSWORD").get()
            keyAlias = providers.environmentVariable("RILL_ANDROID_KEY_ALIAS").get()
            keyPassword = providers.environmentVariable("RILL_ANDROID_KEY_PASSWORD").get()
        }
        buildTypes.getByName("release").signingConfig = signingConfigs.getByName("githubRelease")
    }
    buildFeatures { compose = true; buildConfig = true }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

kotlin {
    jvmToolchain(17)
}

dependencies {
    implementation(platform("androidx.compose:compose-bom:2025.08.01"))
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.ui:ui")
    implementation("androidx.activity:activity-compose:1.10.1")
    implementation("androidx.lifecycle:lifecycle-viewmodel-ktx:2.9.2")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.10.2")
    implementation("io.getstream:stream-webrtc-android:1.3.10")
    implementation("com.journeyapps:zxing-android-embedded:4.3.0")
    testImplementation("junit:junit:4.12")
    testImplementation("org.json:json:20180813")
}
