// The host proof of the pure block of the patched OneUpdatesLauncher.kt, on the JVM. tools/ota-patch-check.sh
// compiles this file with the lines between the two pure markers (in the package of the launcher), and runs it
// with ota-vectors.json. The same checks as main.swift, in the same order.
package com.margelo.nitro.one

import java.io.File
import kotlin.system.exitProcess
import org.json.JSONArray
import org.json.JSONObject

private fun fail(text: String): Nothing {
    System.err.println("error: $text")
    exitProcess(1)
}

private val groupNames =
    listOf(
        "updateId", "manifest", "refusal", "badUpdate", "bytecodeVersion", "prune", "utf8", "updatesUrl",
        "state", "selection", "answer", "staging", "served", "fields", "launch", "bytecodeFits", "finish"
    )

private var count = 0

private fun check(group: String, name: String, got: String?, expected: String?) {
    if (got != expected) fail("$group vector \"$name\": got ${show(got)}, expected ${show(expected)}")
    count += 1
}

private fun show(value: String?): String = value?.let { JSONObject.quote(it) } ?: "nil"

private fun JSONObject.text(key: String): String = get(key) as? String ?: fail("$key is not a text")

private fun JSONObject.optionalText(key: String): String? = if (isNull(key)) null else text(key)

private fun JSONObject.number(key: String): Double = (get(key) as? Number)?.toDouble() ?: fail("$key is not a number")

private fun JSONObject.flag(key: String): Boolean = get(key) as? Boolean ?: fail("$key is not a boolean")

private fun bytes(hex: String): ByteArray = ByteArray(hex.length / 2) { hex.substring(it * 2, it * 2 + 2).toInt(16).toByte() }

// parts: [{"text": t, "repeat": n}] or [{"hex": h}], joined.
private fun parts(value: JSONArray): ByteArray {
    val out = java.io.ByteArrayOutputStream()
    for (index in 0 until value.length()) {
        val part = value.getJSONObject(index)
        if (part.has("hex")) {
            out.write(bytes(part.text("hex")))
        } else {
            out.write(part.text("text").repeat(part.optInt("repeat", 1)).toByteArray(Charsets.UTF_8))
        }
    }
    return out.toByteArray()
}

private fun JSONObject.optionalParts(key: String): String? =
    if (isNull(key)) null else String(parts(getJSONArray(key)), Charsets.UTF_8)

private fun JSONObject.assets(key: String): List<Pair<String, String>> {
    val raw = getJSONArray(key)
    return (0 until raw.length()).map { Pair(raw.getJSONObject(it).text("path"), raw.getJSONObject(it).text("hash")) }
}

// an asset with "pathJson" in place of "path": the JSON text of the path, read by org.json, the JSON
// reader of the launcher.
private fun JSONObject.manifestAssets(key: String): List<Pair<String, String>> {
    val raw = getJSONArray(key)
    return (0 until raw.length()).map {
        val asset = raw.getJSONObject(it)
        val path = if (asset.has("pathJson")) JSONArray("[${asset.text("pathJson")}]").getString(0) else asset.text("path")
        Pair(path, asset.text("hash"))
    }
}

private fun JSONObject.texts(key: String): List<String> {
    val raw = getJSONArray(key)
    return (0 until raw.length()).map { raw.get(it) as? String ?: fail("$key[] is not a text") }
}

fun main(args: Array<String>) {
    if (args.size != 1) fail("usage: ota-patch-check <ota-vectors.json>")
    val root = JSONObject(File(args[0]).readText())
    for (name in root.keys()) if (name !in groupNames) fail("unknown group \"$name\"")
    var total = 0
    fun vectors(group: String): List<Pair<String, JSONObject>> {
        val items = root.optJSONArray(group) ?: fail("$group is not a list")
        if (items.length() == 0) fail("the group \"$group\" has no vector")
        total += items.length()
        return (0 until items.length()).map { Pair(items.getJSONObject(it).text("name"), items.getJSONObject(it)) }
    }

    for ((name, v) in vectors("updateId")) {
        check("updateId", name, FerrobaseOta.updateId(v.text("runtimeVersion"), v.text("launchHash"), v.assets("assets")), v.text("id"))
    }

    for ((name, v) in vectors("manifest")) {
        val verdict =
            FerrobaseOta.manifestVerdict(
                v.text("id"), v.text("runtimeVersion"), v.text("launchHash"), v.manifestAssets("assets"),
                v.text("binaryRuntimeVersion")
            )
        check("manifest", name, verdict, v.text("verdict"))
        check("manifest", "$name check", FerrobaseOta.manifestErrorCode(verdict, "check"), v.optionalText("checkCode"))
        check("manifest", "$name fetch", FerrobaseOta.manifestErrorCode(verdict, "fetch"), v.optionalText("fetchCode"))
    }

    for ((name, v) in vectors("refusal")) {
        val got = FerrobaseOta.refusalMessage(v.number("status").toInt(), parts(v.getJSONArray("body")))
        check("refusal", name, got, v.optionalParts("message"))
    }

    for ((name, v) in vectors("badUpdate")) {
        val reason = String(parts(v.getJSONArray("reason")), Charsets.UTF_8)
        check("badUpdate", name, FerrobaseOta.badUpdateMessage(v.text("id"), reason), v.optionalParts("message"))
    }

    for ((name, v) in vectors("bytecodeVersion")) {
        val expected = if (v.isNull("version")) null else v.number("version").toLong()
        check("bytecodeVersion", name, FerrobaseOta.bytecodeVersion(bytes(v.text("hex")))?.toString(), expected?.toString())
    }

    for ((name, v) in vectors("prune")) {
        val raw = v.getJSONArray("list")
        val list =
            (0 until raw.length()).map {
                val entry = raw.getJSONObject(it)
                FerrobaseRefused(entry.text("id"), entry.number("at"), entry.text("reason"))
            }
        val got = FerrobaseOta.pruneRefused(list, v.number("now")).map { it.id }
        check("prune", name, got.joinToString(","), v.texts("kept").joinToString(","))
    }

    // the text of valid bytes must give the same bytes back.
    for ((name, v) in vectors("utf8")) {
        val data = bytes(v.text("hex"))
        val text = FerrobaseOta.strictUtf8(data)
        val got =
            when {
                text == null -> "invalid"
                text.toByteArray(Charsets.UTF_8).contentEquals(data) -> "valid"
                else -> "changed"
            }
        check("utf8", name, got, if (v.flag("valid")) "valid" else "invalid")
    }

    for ((name, v) in vectors("updatesUrl")) {
        val file = if (v.isNull("fileHex")) null else bytes(v.text("fileHex"))
        val got = FerrobaseOta.updatesUrl(v.flag("exists"), file, v.optionalText("buildTime"))
        check("updatesUrl", name, got, v.optionalText("url"))
    }

    for ((name, v) in vectors("state")) {
        val fields = FerrobaseOta.stateFields(JSONObject(v.text("json")))
        check("state", "$name valid", (fields != null).toString(), v.flag("valid").toString())
        if (fields == null) continue
        check("state", "$name selected", fields.selected, v.optionalText("selected"))
        check("state", "$name previous", fields.previous, v.optionalText("previous"))
        check("state", "$name refused", fields.refused.joinToString(",") { it.id }, v.texts("refused").joinToString(","))
    }

    // a sequence of the launcher's decisions: "name" is fetch(), "check" is check(), "staged" is the
    // end of a download, "launch" is the selection at a launch.
    for ((name, v) in vectors("selection")) {
        val embeddedId = v.text("embeddedId")
        var running = v.text("running")
        var selection = FerrobaseSelection(v.optionalText("selected"), v.optionalText("previous"))
        val steps = v.getJSONArray("steps")
        for (index in 0 until steps.length()) {
            val step = steps.getJSONObject(index)
            val label = "$name step ${index + 1}"
            when (step.text("op")) {
                "name" -> {
                    val (next, action) =
                        FerrobaseOta.afterNamed(selection, step.text("id"), running, embeddedId, step.flag("onDisk"))
                    selection = next
                    check("selection", "$label action", action.name.lowercase(), step.text("action"))
                }
                "check" -> {
                    val (next, available) = FerrobaseOta.afterChecked(selection, step.text("id"), running, embeddedId)
                    selection = next
                    check("selection", "$label result", if (available) "available" else "none", step.text("result"))
                }
                "staged" -> selection = FerrobaseOta.select(selection, step.text("id"), running)
                "launch" -> {
                    val (launched, next) =
                        FerrobaseOta.launch(selection, step.texts("candidates").toSet(), step.flag("hasUrl"))
                    selection = next
                    check("selection", "$label launched", launched, step.optionalText("launched"))
                    running = launched ?: embeddedId
                }
                else -> fail("$label: unknown op")
            }
            check("selection", "$label selected", selection.selected, step.optionalText("selected"))
            check("selection", "$label previous", selection.previous, step.optionalText("previous"))
        }
    }

    // the bytes that the launcher reads of a manifest answer at most, and the verdict of a body.
    for ((name, v) in vectors("answer")) {
        val status = v.number("status").toInt()
        check("answer", "$name limit", FerrobaseOta.answerLimit(status).toString(), v.number("limit").toInt().toString())
        check("answer", "$name verdict", FerrobaseOta.bodyVerdict(status, v.number("count").toInt()), v.text("verdict"))
    }

    // whether a download that ends is recorded: the manifest URL now must be the one that the fetch read.
    for ((name, v) in vectors("staging")) {
        val keep = FerrobaseOta.keepsFetch(v.text("fetchedFrom"), v.optionalText("now"))
        check("staging", "$name keep", keep.toString(), v.flag("keep").toString())
    }

    // the verdict of the body of a 2xx manifest answer for the runtime version of the binary (final review, S2).
    for ((name, v) in vectors("served")) {
        val got = FerrobaseOta.servedVerdict(parts(v.getJSONArray("body")), v.text("binaryRuntimeVersion"))
        check("served", name, got, v.text("verdict"))
    }

    // the fields of a manifest that pass the content checks (the gate of contentVerdict), and its
    // metadata.bytecodeVersion when it is a number (final review, S2 and S5).
    for ((name, v) in vectors("fields")) {
        val fields = FerrobaseOta.usableFields(v.text("json"))
        check("fields", "$name usable", (fields != null).toString(), v.flag("usable").toString())
        val expected = if (v.isNull("bytecodeVersion")) null else v.number("bytecodeVersion")
        check("fields", "$name bytecodeVersion", fields?.bytecodeVersion?.toString(), expected?.toString())
    }

    // the place of a downloaded update at a launch, and whether it is refused (final review, S1).
    for ((name, v) in vectors("launch")) {
        val (place, refuse) =
            FerrobaseOta.launchPlace(
                v.flag("runtimeMatches"), v.flag("skipped"), v.flag("failed"), v.number("successes").toInt()
            ) { v.flag("intact") }
        check("launch", "$name place", place, v.text("place"))
        check("launch", "$name refuse", refuse.toString(), v.flag("refuse").toString())
    }

    // whether the launch file fits the bytecode version of the manifest and of the binary (final review, S5).
    for ((name, v) in vectors("bytecodeFits")) {
        val version = if (v.isNull("version")) null else v.number("version")
        val embedded = if (v.isNull("embeddedHex")) null else bytes(v.text("embeddedHex"))
        val fits = FerrobaseOta.bytecodeFits(version, bytes(v.text("launchHex")), embedded)
        check("bytecodeFits", name, fits.toString(), v.flag("fits").toString())
    }

    // the end of a download: the manifest URL first, then a copy that another fetch staged, then the hashes
    // (final review, S2). "hashed": whether the hashes were read.
    for ((name, v) in vectors("finish")) {
        var hashed = false
        val action =
            FerrobaseOta.finishAction(v.text("fetchedFrom"), v.optionalText("now"), { v.flag("stagedComplete") }) {
                hashed = true
                v.flag("intact")
            }
        check("finish", "$name action", action, v.text("action"))
        check("finish", "$name hashed", hashed.toString(), v.flag("hashed").toString())
    }

    if (count == 0) fail("no vector ran")
    println("kotlin: $count checks of $total vectors ok")
}
