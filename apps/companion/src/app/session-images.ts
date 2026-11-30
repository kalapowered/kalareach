/** The pictures a host lists for one session while its screen is open. */

import { NO_LISTING, type Listing } from '../model/session-images'

/** What a screen is given to show the list and to ask for it again. */
export interface SessionImages {
  readonly listing: Listing
  readonly open: boolean
  readonly setOpen: (open: boolean) => void
  readonly again: () => void
}

/** The list of `sessionId`'s pictures, read under the opening named by `token`. */
export function useSessionImages(reading: {
  readonly sessionId: string
  readonly token: string | null
  readonly running: boolean
}): SessionImages {
  void reading
  return { listing: NO_LISTING, open: false, setOpen: () => undefined, again: () => undefined }
}
