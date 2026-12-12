package to.kala.reach

import android.os.Build
import android.view.View
import android.webkit.WebView
import androidx.core.graphics.Insets
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat

internal fun installKeyboardInsets(root: View, page: () -> WebView?) {
  // Older WebViews can keep the full viewport behind the keyboard. Reserve the space
  // here once. getInsets takes the maximum on each side where the keyboard and bars overlap.
  ViewCompat.setOnApplyWindowInsetsListener(root) { content, insets ->
    val edges = WindowInsetsCompat.Type.systemBars() or
      WindowInsetsCompat.Type.displayCutout() or
      WindowInsetsCompat.Type.ime()
    val padding = insets.getInsets(edges)
    content.setPadding(padding.left, padding.top, padding.right, padding.bottom)
    // Both viewports shrink together. Tell the page only whether the keyboard is visible.
    val visible = insets.isVisible(WindowInsetsCompat.Type.ime())
    page()?.evaluateJavascript(
      "document.documentElement?.toggleAttribute('data-native-ime', $visible)",
      null,
    )
    withoutPadding(insets, edges)
  }
}

/** Do not let the WebView apply the same space again. */
@Suppress("DEPRECATION")
private fun withoutPadding(insets: WindowInsetsCompat, edges: Int): WindowInsetsCompat {
  val remaining = WindowInsetsCompat.Builder(insets)
  if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
    remaining.setInsets(edges, Insets.NONE)
  } else {
    // Android 10 reports the bars and keyboard together in the system window insets.
    remaining.setSystemWindowInsets(Insets.NONE).setStableInsets(Insets.NONE)
  }
  return remaining.build().consumeDisplayCutout()
}
