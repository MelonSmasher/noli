// JVM host for the generated Kotlin bindings (tests/hosts/run.sh). The
// bindings are compiled from crates/noli-client-mobile/bindings/kotlin as
// committed; the native library comes from -Djna.library.path.
plugins {
    kotlin("jvm") version "2.2.21"
    application
}

repositories { mavenCentral() }

dependencies {
    implementation("net.java.dev.jna:jna:5.17.0")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-core:1.10.2")
}

kotlin {
    jvmToolchain(21)
    sourceSets["main"].kotlin.srcDir("../../../bindings/kotlin")
}

application { mainClass.set("MainKt") }

tasks.named<JavaExec>("run") {
    systemProperty("jna.library.path", providers.gradleProperty("nativeDir").get())
}
