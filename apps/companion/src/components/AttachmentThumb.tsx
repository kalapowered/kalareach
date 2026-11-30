/**
 * The small picture of an attached image, when the host made one.
 *
 * A completed upload of an image carries a bounded PNG thumbnail in its handle. It is shown beside
 * the file's name as the picture itself and says nothing the name does not, so it is decorative to
 * a screen reader. A handle kept on the device carries none (a record is too small to hold one), and
 * a file that is not an image has none: the chip is then the name alone.
 */

import { useMemo, useState, type ReactNode } from 'react'

import type { DraftAttachment } from '../model/drafts'
import { checkThumbnail } from '../model/session-images'

/**
 * The picture, or nothing. The thumbnail goes through the check the list of a session's pictures
 * makes: a text that is not unpadded base64url, bytes that are not a whole PNG of the size the
 * preview says, and a thumbnail over the limits are no picture. A picture the platform then cannot
 * decode is taken away; the file's name beside it is its chip.
 */
export function AttachmentThumb({ attachment }: { readonly attachment: DraftAttachment }): ReactNode {
  const preview = attachment.handle?.preview ?? null
  const picture = useMemo(() => checkThumbnail(preview).picture, [preview])
  const [undecoded, setUndecoded] = useState<string | null>(null)
  if (picture === null || undecoded === picture.address) return null
  return (
    <img
      className="attachment-thumb"
      data-testid="attachment-thumb"
      alt=""
      src={picture.address}
      onError={() => {
        setUndecoded(picture.address)
      }}
    />
  )
}
