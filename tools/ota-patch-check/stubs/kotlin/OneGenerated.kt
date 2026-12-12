// Stubs of One's generated Nitro types for the host compile of OneUpdatesLauncher.kt
// (tools/ota-patch-check.sh).
package com.margelo.nitro.one

enum class OneUpdatesCheckType { NONE, AVAILABLE }

enum class OneUpdatesFetchType { NONE, FETCHED }

data class OneUpdatesCheckResult(val type: OneUpdatesCheckType, val manifestJson: String?)

data class OneUpdatesFetchResult(val type: OneUpdatesFetchType, val manifestJson: String?)
