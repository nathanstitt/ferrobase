// A JVM build of the pure rules of the Kotlin modules and their unit tests. It needs no Android SDK, so CI on Linux
// runs it too. The app build does not use it.
rootProject.name = "ferrobase-native-rules-test"

dependencyResolutionManagement {
    repositories {
        mavenCentral()
    }
}

pluginManagement {
    repositories {
        gradlePluginPortal()
        mavenCentral()
    }
}
