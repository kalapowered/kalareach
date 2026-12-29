// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Pictures: decoded the way up that they were taken, and photos made ready to send.

package to.kala.reach.ui.session

import android.graphics.Bitmap
import android.graphics.ImageDecoder
import java.io.File

/** The longer side of a photo that is sent: more shows an agent nothing and takes longer to arrive. */
private const val MOST_SIDE = 2560

/** The kinds that cameras write. */
internal val PHOTOS = setOf("image/jpeg", "image/heic", "image/heif")

/** [source] upright, with its longer side at most [most]. */
internal fun upright(source: ImageDecoder.Source, most: Int): Bitmap =
    ImageDecoder.decodeBitmap(source) { decoder, info, _ ->
        decoder.allocator = ImageDecoder.ALLOCATOR_SOFTWARE
        val longer = maxOf(info.size.width, info.size.height)
        if (longer > most) {
            decoder.setTargetSize(
                (info.size.width * most / longer).coerceAtLeast(1),
                (info.size.height * most / longer).coerceAtLeast(1),
            )
        }
    }

/**
 * A photo as a JPEG that an agent can read: upright, of a size that arrives soon, and without what
 * the camera noted about it, such as where it was taken.
 */
internal fun savePhoto(source: ImageDecoder.Source, into: File) {
    val bitmap = upright(source, MOST_SIDE)
    into.outputStream().use { check(bitmap.compress(Bitmap.CompressFormat.JPEG, 90, it)) }
    bitmap.recycle()
}
