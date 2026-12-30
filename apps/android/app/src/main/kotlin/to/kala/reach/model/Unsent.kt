// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach.model

import android.content.Context
import android.util.AtomicFile
import org.json.JSONArray
import org.json.JSONObject
import java.io.File

/** What is kept of a draft while the app is gone. Its files don't outlive the app. */
class Kept(val text: String, val over: ULong?, val awaited: String?, val files: List<String>) {
    fun json(): JSONObject = JSONObject()
        .put("text", text).put("over", over?.toLong()).put("awaited", awaited).put("files", JSONArray(files))

    companion object {
        fun of(json: JSONObject) = Kept(
            json.getString("text"),
            if (json.has("over")) json.getLong("over").toULong() else null,
            if (json.has("awaited")) json.getString("awaited") else null,
            json.getJSONArray("files").strings(),
        )
    }
}

/**
 * What the person wrote and hasn't sent, for when the app is ended behind their back. A file of our
 * own: what the system keeps of an activity goes when the app is updated. Written as the app leaves
 * the screen, and thrown away once it is there again, so that no older copy brings back what was sent.
 */
class UnsentFile(context: Context, name: String = "unsent.json") {
    private val file = AtomicFile(File(context.noBackupFilesDir, name))

    fun write(unsent: JSONObject) {
        val out = runCatching { file.startWrite() }.getOrNull() ?: return
        runCatching { out.write(unsent.toString().toByteArray()) }
            .onSuccess { file.finishWrite(out) }.onFailure { file.failWrite(out) }
    }

    fun read(): JSONObject? = runCatching { JSONObject(file.readFully().decodeToString()) }.getOrNull()

    fun discard() = file.delete()
}

internal fun JSONArray.strings() = List(length()) { getString(it) }
