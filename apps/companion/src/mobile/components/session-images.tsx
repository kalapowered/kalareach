/**
 * The pictures sent in one session: a list the person opens, read from the host and drawn from
 * thumbnails the page has checked.
 *
 * A file is a picture where the page could verify its thumbnail and a chip, its name and the reason
 * it is not drawn, where it could not. The list says nothing of where in the conversation a picture
 * was sent: it is the session's pictures, newest first, in the order the host gives them. A picture
 * is content, so a screen reader reads it by its file's name, and the caption beside it is not read
 * a second time. A picture the platform cannot decode becomes a chip.
 */

import { useId, type ReactNode } from 'react'

import { Button } from '../../components/ui'
import type { SessionImages } from '../../app/session-images'
import { HELD_MAX_ENTRIES, type ChipReason, type Listing } from '../../model/session-images'

/** What a chip says of why its file is not drawn, after the file's name. */
const REASON_WORDS: Readonly<Record<ChipReason, string>> = {
  'another-session': 'not from this session',
  'not-an-image': 'not an image',
  'no-preview': 'no preview',
  'not-a-png': 'not a PNG',
  'too-large': 'too large',
  'size-differs': 'size differs from its claim',
  'not-shown': 'could not be shown'
}

/** What the open list says where it has no files to show. */
function note(listing: Listing): string | null {
  if (listing.entries.length > 0) return null
  if (listing.status === 'idle' || listing.status === 'reading') return 'Reading the pictures…'
  if (listing.status === 'not_served') {
    return 'This host cannot list the pictures of a session yet. Update the host to see them here.'
  }
  if (listing.status === 'refused') return listing.words ?? 'The host did not list the pictures.'
  return 'No pictures have been sent in this session.'
}

export function SessionImagesPanel({
  images,
  target
}: {
  readonly images: SessionImages
  readonly target: number
}): ReactNode {
  const { listing, open, setOpen, again } = images
  const bodyId = useId()
  const words = open ? note(listing) : null
  return (
    <section className="m-images" data-testid="session-images" data-status={listing.status}>
      <Button
        aria-expanded={open}
        aria-controls={open ? bodyId : undefined}
        data-testid="session-images-toggle"
        style={{ minBlockSize: target }}
        onClick={() => {
          setOpen(!open)
        }}
      >
        <span>Pictures in this session</span>
      </Button>
      {open ? (
        <div id={bodyId} className="m-images-body">
          {words === null ? null : (
            <p className="m-images-note" role="status" data-testid="session-images-note">
              {words}
            </p>
          )}
          {listing.entries.length > 0 ? (
            <ul className="m-images-list" data-testid="session-images-list">
              {listing.entries.map((entry) => (
                <li key={entry.key} className="m-images-item">
                  {entry.picture === null ? (
                    <span className="attachment-chip" data-testid="session-image-chip">
                      {`${entry.name}, ${REASON_WORDS[entry.reason]}`}
                    </span>
                  ) : (
                    <>
                      <img
                        className="m-images-picture"
                        data-testid="session-image"
                        alt={entry.name}
                        src={entry.picture.address}
                        width={entry.picture.width}
                        height={entry.picture.height}
                        onError={() => {
                          images.undraw(entry.key, entry.picture.address)
                        }}
                      />
                      <span className="m-images-name" aria-hidden="true">
                        {entry.name}
                      </span>
                    </>
                  )}
                </li>
              ))}
            </ul>
          ) : null}
          {listing.capped ? (
            <p className="m-images-note" data-testid="session-images-capped">
              {`Showing the newest ${String(Math.min(listing.entries.length, HELD_MAX_ENTRIES))}.`}
            </p>
          ) : null}
          {listing.status === 'listed' || listing.status === 'refused' ? (
            <Button
              data-testid="session-images-again"
              style={{ minBlockSize: target }}
              onClick={again}
            >
              {listing.status === 'refused' ? 'Try again' : 'Read again'}
            </Button>
          ) : null}
        </div>
      ) : null}
    </section>
  )
}
