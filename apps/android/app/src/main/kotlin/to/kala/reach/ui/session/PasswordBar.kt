// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The bar while a program asks for a password: dots, no suggestions, and nothing kept. What is typed
// goes to that program only; it is no message, so nothing shows it as being sent.

package to.kala.reach.ui.session

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicSecureTextField
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.input.TextFieldState
import androidx.compose.foundation.text.input.TextObfuscationMode
import androidx.compose.foundation.text.input.clearText
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.ArrowUpward
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import to.kala.reach.R
import to.kala.reach.design.IconAction
import to.kala.reach.design.Space
import to.kala.reach.design.Type
import to.kala.reach.design.kala
import to.kala.reach.model.AppModel
import to.kala.reach.model.SessionRef
import to.kala.reach.ui.rememberAfterTyping

/** [question] is the number the answer names. */
@Composable
fun PasswordBar(model: AppModel, ref: SessionRef, question: ULong) {
    val p = kala
    // Never saveable: the system would write it to the phone's disk.
    val words = remember(question) { TextFieldState() }
    var sending by remember(question) { mutableStateOf(false) }
    val ready = words.text.isNotEmpty() && !sending
    // A keyboard that stayed up would type on into the message field, which keeps what it is given.
    val focus = LocalFocusManager.current
    DisposableEffect(question) { onDispose { focus.clearFocus() } }
    fun send() {
        if (words.text.isEmpty() || sending) return
        val text = words.text.toString()
        words.clearText()
        sending = true
        model.attempt {
            try {
                model.core.password(ref.machine, ref.session, question, text)
            } finally {
                sending = false
            }
        }
    }
    val afterTyping = rememberAfterTyping()
    val label = stringResource(R.string.password)
    Column(Modifier.fillMaxWidth()) {
        Text(
            stringResource(R.string.asks_password),
            Modifier.padding(horizontal = Space.m),
            style = Type.footnote, color = p.inkSecond,
        )
        Row(Modifier.fillMaxWidth().padding(horizontal = Space.xs, vertical = Space.xxs), verticalAlignment = Alignment.CenterVertically) {
            Box(
                Modifier
                    .weight(1f)
                    .heightIn(min = 48.dp)
                    .clip(RoundedCornerShape(24.dp))
                    .background(p.surface)
                    .border(1.dp, p.line, RoundedCornerShape(24.dp))
                    .padding(horizontal = Space.m, vertical = 12.dp),
                contentAlignment = Alignment.CenterStart,
            ) {
                BasicSecureTextField(
                    state = words,
                    modifier = Modifier.fillMaxWidth().testTag("password").semantics { contentDescription = label },
                    textStyle = Type.body.copy(color = p.ink),
                    cursorBrush = SolidColor(p.sageText),
                    textObfuscationMode = TextObfuscationMode.Hidden,
                    keyboardOptions = KeyboardOptions(
                        keyboardType = KeyboardType.Password, imeAction = ImeAction.Send, autoCorrectEnabled = false,
                    ),
                    onKeyboardAction = { send() },
                    decorator = { inner ->
                        if (words.text.isEmpty()) Text(label, style = Type.body, color = p.inkThird)
                        inner()
                    },
                )
            }
            Spacer(Modifier.width(6.dp))
            IconAction(
                Icons.Rounded.ArrowUpward, stringResource(R.string.send_password), { afterTyping(::send) },
                Modifier.testTag("send-password"),
                ground = if (ready) p.sage else p.fill,
                tint = if (ready) p.onSage else p.inkThird,
                enabled = ready,
            )
        }
    }
}
