// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The question before a session ends.

package to.kala.reach.ui

import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.ui.res.stringResource
import to.kala.reach.R
import to.kala.reach.model.AppModel
import to.kala.reach.model.Ending

@Composable
fun EndQuestion(model: AppModel, asked: Ending, onDismiss: () -> Unit) {
    // Something else runs there now: a yes to what was asked is none for that. By what it would
    // stop, not by the program in front, which a loop in a shell changes all the time.
    fun other(): Boolean {
        val session = model.session(asked.ref) ?: return false
        val stops = model.stops(asked.ref, session)
        return stops != null && stops != asked.stops || asked.front != null && session.front != asked.front
    }
    if (other()) {
        LaunchedEffect(asked) { onDismiss() }
        return
    }
    val stops = asked.stops?.let { stringResource(R.string.end_session_stops, it) }
    val lost = stringResource(R.string.end_session_unsent).takeIf { asked.unsent }
    val resumes = stringResource(R.string.end_session_resumes).takeIf { asked.resumes }
    Confirm(
        stringResource(R.string.end_session_title),
        listOfNotNull(stops, lost, resumes).joinToString(" "),
        stringResource(R.string.end_session),
        onDismiss = onDismiss,
    ) { if (!other()) model.end(asked.ref) }
}
