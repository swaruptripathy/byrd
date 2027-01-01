plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "dev.wristagent.watch"
    compileSdk = 34

    defaultConfig {
        applicationId = "dev.wristagent.watch"
        // Targets OPPO Watch OW19W8 (Wear OS 2.45 / Android 9) and every newer Wear OS / Android watch
        minSdk = 28
        targetSdk = 34
        versionCode = 1
        versionName = "0.1.0"
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro"
            )
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    kotlinOptions {
        jvmTarget = "17"
    }
}

dependencies {
    // Intentionally zero Google Play Services, zero AndroidX, and zero Jetpack Compose
    // to keep RAM minimal on 1 GB Wear OS 2 watches.
    implementation("com.squareup.okhttp3:okhttp:4.12.0")
}
