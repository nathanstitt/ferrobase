// Stubs of the React Native types that OneUpdatesLauncher.kt uses, for a compile on the host
// (tools/ota-patch-check.sh). Only the members that the launcher uses.
package com.facebook.react

interface ReactApplication {
    val reactHost: ReactHost?
}

interface ReactHost {
    val lifecycleState: com.facebook.react.common.LifecycleState

    fun destroy(reason: String, ex: Exception?, onDestroyFinished: (Boolean) -> Unit): Any?

    fun onHostResume(activity: android.app.Activity?)

    fun reload(reason: String): Any?
}
