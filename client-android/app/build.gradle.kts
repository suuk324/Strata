import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    id("com.android.application") version "8.13.2"
    id("org.jetbrains.kotlin.android") version "2.2.21"
}

android {
    namespace = "com.strata.remote"
    compileSdk = 36

    defaultConfig {
        applicationId = "com.strata.remote"
        minSdk = 31
        targetSdk = 36
        versionCode = 1
        versionName = "0.1.0"
        ndk { abiFilters += setOf("arm64-v8a", "x86_64") }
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
    inputs.files(fileTree(rootProject.layout.projectDirectory.dir("../host-windows/crates/lumadesk-proto")))
    outputs.dir(output)
    commandLine("cargo", "ndk", "-t", "arm64-v8a", "-t", "x86_64", "--platform", "31",
        "-o", output.get().asFile.absolutePath, "build", "--locked", "--release")
}

tasks.named("preBuild") {
    dependsOn(buildStrataNative)
}

dependencies {
    testImplementation("junit:junit:4.13.2")
}
