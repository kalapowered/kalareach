/**
 * The pictures sent in one session: a list the person opens, read from the host and drawn from
 * thumbnails the page has checked.
 *
 * A file is a picture where the page could verify its thumbnail and a chip, its name alone, where
 * it could not. The list says nothing of where in the conversation a picture was sent: it is the
 * session's pictures, newest first, in the order the host gives them. A picture is content, so a
 * screen reader reads it by its file's name, and the caption beside it is not read a second time.
 */

import { useId, type ReactNode } from 'react'

import { Button } from '../../components/ui'
import type { SessionImages } from '../../app/session-images'
import { HELD_MAX_ENTRIES, type Listing } from '../../model/session-images'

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
        aria-controls={bodyId}
        data-testid="session-images-toggle"
        style={{ minBlockSize: target }}
        onClick={() => {
          setOpen(!open)
        }}
      >
        Pictures in this session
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
                      {entry.name}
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
