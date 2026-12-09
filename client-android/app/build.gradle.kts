import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    id("com.android.application") version "8.13.2"
    id("org.jetbrains.kotlin.android") version "2.2.21"
    id("org.jetbrains.kotlin.plugin.compose") version "2.2.21"
}

val releaseKeystore = providers.environmentVariable("STRATA_ANDROID_KEYSTORE")
    .orElse(providers.gradleProperty("strataAndroidKeystore"))
val releaseStorePassword = providers.environmentVariable("STRATA_ANDROID_STORE_PASSWORD")
    .orElse(providers.gradleProperty("strataAndroidStorePassword"))
val releaseKeyAlias = providers.environmentVariable("STRATA_ANDROID_KEY_ALIAS")
    .orElse(providers.gradleProperty("strataAndroidKeyAlias"))
val releaseKeyPassword = providers.environmentVariable("STRATA_ANDROID_KEY_PASSWORD")
    .orElse(providers.gradleProperty("strataAndroidKeyPassword"))
val signingValues = listOf(releaseKeystore, releaseStorePassword, releaseKeyAlias, releaseKeyPassword)
require(signingValues.none { it.isPresent } || signingValues.all { it.isPresent }) {
    "Configure all four Strata Android signing values together."
}

android {
    namespace = "com.strata.remote"
    compileSdk = 36
    ndkVersion = "28.2.13676358"

    defaultConfig {
        applicationId = "com.strata.remote"
        minSdk = 26
        targetSdk = 36
        versionCode = 27
        versionName = "5.0.2"
        ndk { abiFilters += setOf("armeabi-v7a", "arm64-v8a", "x86_64") }
    }

    buildFeatures {
        buildConfig = true
        compose = true
    }

    if (releaseKeystore.isPresent) {
        val stableRelease = signingConfigs.create("stableRelease") {
            storeFile = rootProject.file(releaseKeystore.get())
            storePassword = releaseStorePassword.get()
            keyAlias = releaseKeyAlias.get()
            keyPassword = releaseKeyPassword.get()
        }
        buildTypes.getByName("release").signingConfig = stableRelease
    }

    sourceSets.getByName("main").jniLibs.srcDir(layout.buildDirectory.dir("strataJni"))
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

kotlin { compilerOptions { jvmTarget.set(JvmTarget.JVM_17) } }

val buildStrataNative by tasks.registering(Exec::class) {
    val nativeDir = rootProject.layout.projectDirectory.dir("native")
    val output = layout.buildDirectory.dir("strataJni")
    workingDir(nativeDir)
    inputs.files(fileTree(nativeDir) { exclude("target/**") })
    inputs.files(fileTree(rootProject.layout.projectDirectory.dir("../host-windows/crates/strata-core")))
    inputs.files(fileTree(rootProject.layout.projectDirectory.dir("../host-windows/crates/strata-core-ffi")))
    inputs.files(fileTree(rootProject.layout.projectDirectory.dir("../host-windows/crates/lumadesk-proto")))
    outputs.dir(output)
    val pageSizeFlags = listOfNotNull(
        providers.environmentVariable("RUSTFLAGS").orNull?.takeIf(String::isNotBlank),
        "-C link-arg=-Wl,-z,max-page-size=16384",
    ).joinToString(" ")
    inputs.property("rustflags", pageSizeFlags)
    inputs.property("nativeAbis", "armeabi-v7a,arm64-v8a,x86_64")
    inputs.property("nativePlatform", 26)
    environment("RUSTFLAGS", pageSizeFlags)
    if (gradle.startParameter.isOffline) environment("CARGO_NET_OFFLINE", "true")
    commandLine("cargo", "ndk", "-t", "armeabi-v7a", "-t", "arm64-v8a", "-t", "x86_64", "--platform", "26",
        "-o", output.get().asFile.absolutePath, "build", "--locked", "--release")
}

tasks.named("preBuild") {
    dependsOn(buildStrataNative)
}

dependencies {
    val composeBom = platform("androidx.compose:compose-bom:2025.05.00")
    implementation(composeBom)
    implementation("androidx.core:core-ktx:1.16.0")
    implementation("androidx.lifecycle:lifecycle-runtime-ktx:2.9.0")
    implementation("androidx.activity:activity-compose:1.10.1")
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.ui:ui-graphics")
    implementation("androidx.compose.ui:ui-tooling-preview")
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.material:material-icons-extended")
    implementation("com.google.zxing:core:3.5.4")
    testImplementation("junit:junit:4.13.2")
    testImplementation("org.json:json:20240303")
}
