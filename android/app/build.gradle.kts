plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
}

android {
    namespace = "org.remvia.app"
    compileSdk = 35

    defaultConfig {
        applicationId = "org.remvia.app"
        minSdk = 26
        targetSdk = 35
        versionCode = (System.getenv("REMVIA_VERSION_CODE") ?: "1").toInt()
        versionName = System.getenv("REMVIA_VERSION_NAME") ?: "0.1.0"
        ndk {
            // libremvia.so wird vorher per scripts/build-android-libs.sh gebaut.
            abiFilters += listOf("arm64-v8a", "x86_64")
        }
    }

    signingConfigs {
        // Release-Signatur aus Umgebungsvariablen (CI); sonst Debug-Schlüssel.
        val store = System.getenv("REMVIA_KEYSTORE")
        if (store != null) {
            create("release") {
                storeFile = file(store)
                storePassword = System.getenv("REMVIA_KEYSTORE_PASSWORD")
                keyAlias = System.getenv("REMVIA_KEY_ALIAS")
                keyPassword = System.getenv("REMVIA_KEY_PASSWORD")
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = false
            signingConfig = signingConfigs.findByName("release") ?: signingConfigs.getByName("debug")
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions {
        jvmTarget = "17"
    }
    buildFeatures {
        compose = true
    }
    packaging {
        jniLibs.useLegacyPackaging = false
    }
}

dependencies {
    val composeBom = platform("androidx.compose:compose-bom:2024.12.01")
    implementation(composeBom)
    implementation("androidx.core:core-ktx:1.15.0")
    implementation("androidx.activity:activity-compose:1.9.3")
    implementation("androidx.lifecycle:lifecycle-runtime-ktx:2.8.7")
    implementation("androidx.lifecycle:lifecycle-runtime-compose:2.8.7")
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.material3:material3")
}
