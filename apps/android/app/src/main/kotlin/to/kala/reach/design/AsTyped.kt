// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach.design

import android.text.InputType
import android.view.inputmethod.EditorInfo
import androidx.compose.runtime.Composable
import androidx.compose.ui.ExperimentalComposeUiApi
import androidx.compose.ui.platform.InterceptPlatformTextInput
import androidx.compose.ui.platform.PlatformTextInputMethodRequest

/**
 * Has the keyboard keep to `autoCorrectEnabled = false`, in every field in here. Compose only leaves
 * out the wish for corrections then, and Gboard still makes "npm I" out of "npm i".
 */
@OptIn(ExperimentalComposeUiApi::class)
@Composable
fun AsTyped(content: @Composable () -> Unit) = InterceptPlatformTextInput({ request, next ->
    next.startInputMethod(object : PlatformTextInputMethodRequest {
        override fun createInputConnection(outAttributes: EditorInfo) =
            request.createInputConnection(outAttributes).also {
                val type = outAttributes.inputType
                // An address or a password is another variation, which no keyboard corrects.
                val words = type and (InputType.TYPE_MASK_CLASS or InputType.TYPE_MASK_VARIATION) == InputType.TYPE_CLASS_TEXT
                if (words && type and InputType.TYPE_TEXT_FLAG_AUTO_CORRECT == 0) {
                    outAttributes.inputType = type or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
                }
            }
    })
}, content)
