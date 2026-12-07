/**
 * What the phone's interface draws of the features that this build leaves out.
 *
 * A feature that is false here has no control that a person or a screen reader can reach: the place
 * that would draw its entry draws nothing, and the screen that would open by itself does not. The
 * code underneath is untouched, and so is the desktop. To show a feature again, turn its entry to
 * true here and nowhere else.
 */
export const PHONE_SHOWS = {
  /** The voice call: its entry in the sessions place, and the screen that opens on a held call. */
  voice: false
} as const
