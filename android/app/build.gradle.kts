plugins {
    id("com.android.application")
}

android {
    namespace = "com.grapedjuice.ytmrs"
    compileSdk = 35

    defaultConfig {
        applicationId = "com.grapedjuice.ytmrs"
        minSdk = 26
        targetSdk = 35
        versionCode = 1
        versionName = "0.4.2-android"

        ndk {
            abiFilters += listOf("arm64-v8a")
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
        }
    }

    packaging {
        jniLibs {
            // Load native libs directly from APK without double-copying to /data on install.
            useLegacyPackaging = false
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}
