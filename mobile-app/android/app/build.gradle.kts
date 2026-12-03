import java.io.File
import java.io.FileInputStream
import java.util.Properties
import org.gradle.api.GradleException

plugins {
    id("com.android.application")
    // The Flutter Gradle Plugin must be applied after the Android and Kotlin Gradle plugins.
    id("dev.flutter.flutter-gradle-plugin")
}

// 发布签名配置：优先读取环境变量（CI / 无落盘密钥场景），其次读取本机未提交的 android/key.properties。
val keystoreProperties = Properties()
val keystorePropertiesFile = rootProject.file("key.properties")
if (keystorePropertiesFile.isFile) {
    FileInputStream(keystorePropertiesFile).use { keystoreProperties.load(it) }
}

fun signingProp(envKey: String, propKey: String): String? {
    val envVal = System.getenv(envKey)?.trim()
    if (!envVal.isNullOrEmpty()) return envVal
    val propVal = keystoreProperties.getProperty(propKey)?.trim()
    return if (propVal.isNullOrEmpty()) null else propVal
}

val releaseStorePath = signingProp("MT_ANDROID_KEYSTORE_PATH", "storeFile")
val releaseStorePassword = signingProp("MT_ANDROID_KEYSTORE_PASSWORD", "storePassword")
val releaseKeyAlias = signingProp("MT_ANDROID_KEY_ALIAS", "keyAlias")
val releaseKeyPassword = signingProp("MT_ANDROID_KEY_PASSWORD", "keyPassword")
val releaseStoreFile: File? = releaseStorePath?.let { path ->
    val f = File(path)
    if (f.isAbsolute) f else rootProject.file(path)
}
val hasReleaseSigning = releaseStoreFile != null &&
    releaseStoreFile.isFile &&
    !releaseStorePassword.isNullOrEmpty() &&
    !releaseKeyAlias.isNullOrEmpty() &&
    !releaseKeyPassword.isNullOrEmpty()
val requireReleaseSigning = (project.findProperty("requireReleaseSigning") as? String)
    ?.equals("true", ignoreCase = true) == true ||
    System.getenv("MT_REQUIRE_RELEASE_SIGNING")?.trim()
        ?.equals("true", ignoreCase = true) == true

android {
    namespace = "com.miniterm.mini_term_mobile"
    compileSdk = flutter.compileSdkVersion
    ndkVersion = "28.2.13676358"

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    defaultConfig {
        applicationId = "com.miniterm.mini_term_mobile"
        minSdk = maxOf(23, flutter.minSdkVersion)
        targetSdk = flutter.targetSdkVersion
        versionCode = flutter.versionCode
        versionName = flutter.versionName
    }

    signingConfigs {
        if (hasReleaseSigning) {
            create("release") {
                storeFile = releaseStoreFile
                storePassword = releaseStorePassword
                keyAlias = releaseKeyAlias
                keyPassword = releaseKeyPassword
            }
        }
    }

    buildTypes {
        release {
            if (hasReleaseSigning) {
                signingConfig = signingConfigs.getByName("release")
            } else if (requireReleaseSigning) {
                throw GradleException(
                    "Release signing is required (-PrequireReleaseSigning=true) but keystore config is missing. " +
                        "Provide android/key.properties or MT_ANDROID_KEYSTORE_* env vars."
                )
            } else {
                // 本地调试 `flutter run --release` 无 keystore 时回退 debug 签名
                signingConfig = signingConfigs.getByName("debug")
            }
        }
    }
}

kotlin {
    compilerOptions {
        jvmTarget = org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17
    }
}

flutter {
    source = "../.."
}
