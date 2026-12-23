// Compiles each pure rules file of the modules (plain Kotlin and java.*, no Android or OkHttp import) with the
// tests in src/test/kotlin. Run: gradle -p native/android/rules-test test (JDK 17).
plugins {
    kotlin("jvm") version "2.2.21"
}

kotlin {
    jvmToolchain(17)
}

sourceSets {
    main {
        kotlin {
            srcDir("../src/main/java")
            include("**/*Rules.kt")
        }
    }
}

dependencies {
    testImplementation(kotlin("test"))
}

tasks.test {
    useJUnitPlatform()
}
