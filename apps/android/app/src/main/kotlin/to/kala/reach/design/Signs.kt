// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach.design

import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.HelpOutline
import androidx.compose.material.icons.automirrored.outlined.Logout
import androidx.compose.material.icons.automirrored.outlined.Undo
import androidx.compose.material.icons.outlined.AddBox
import androidx.compose.material.icons.outlined.BarChart
import androidx.compose.material.icons.outlined.Bolt
import androidx.compose.material.icons.outlined.Checklist
import androidx.compose.material.icons.outlined.CleaningServices
import androidx.compose.material.icons.outlined.CloseFullscreen
import androidx.compose.material.icons.outlined.ContentCopy
import androidx.compose.material.icons.outlined.ContentPaste
import androidx.compose.material.icons.outlined.Description
import androidx.compose.material.icons.outlined.DonutLarge
import androidx.compose.material.icons.outlined.Edit
import androidx.compose.material.icons.outlined.Folder
import androidx.compose.material.icons.outlined.History
import androidx.compose.material.icons.outlined.Language
import androidx.compose.material.icons.outlined.Map
import androidx.compose.material.icons.outlined.Memory
import androidx.compose.material.icons.outlined.PlayArrow
import androidx.compose.material.icons.outlined.PlayCircle
import androidx.compose.material.icons.outlined.SaveAlt
import androidx.compose.material.icons.outlined.Search
import androidx.compose.material.icons.outlined.Shield
import androidx.compose.material.icons.outlined.Speed
import androidx.compose.material.icons.rounded.Stop
import androidx.compose.material.icons.outlined.Terminal
import androidx.compose.ui.graphics.vector.ImageVector

/**
 * The pictures that the computer has names for, on buttons and in the rows of a conversation. None for
 * a name that this app doesn't know.
 */
fun sign(name: String): ImageVector? = when (name) {
    "boost" -> Icons.Outlined.Bolt
    "clear" -> Icons.Outlined.CleaningServices
    "command" -> Icons.Outlined.Terminal
    "compact" -> Icons.Outlined.CloseFullscreen
    "context" -> Icons.Outlined.DonutLarge
    "copy" -> Icons.Outlined.ContentCopy
    "edit" -> Icons.Outlined.Edit
    "effort" -> Icons.Outlined.Speed
    "exit" -> Icons.AutoMirrored.Outlined.Logout
    "file" -> Icons.Outlined.Description
    "folder" -> Icons.Outlined.Folder
    "help" -> Icons.AutoMirrored.Outlined.HelpOutline
    "model" -> Icons.Outlined.Memory
    "new" -> Icons.Outlined.AddBox
    "paste" -> Icons.Outlined.ContentPaste
    "permissions" -> Icons.Outlined.Shield
    "plan" -> Icons.Outlined.Map
    "resume" -> Icons.Outlined.History
    "review" -> Icons.Outlined.Checklist
    "run" -> Icons.Outlined.PlayArrow
    "save" -> Icons.Outlined.SaveAlt
    "search" -> Icons.Outlined.Search
    "start" -> Icons.Outlined.PlayCircle
    "stop" -> Icons.Rounded.Stop
    "undo" -> Icons.AutoMirrored.Outlined.Undo
    "usage" -> Icons.Outlined.BarChart
    "web" -> Icons.Outlined.Language
    else -> null
}
