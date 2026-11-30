/** The pictures sent in one session: a list the person opens. */

import type { ReactNode } from 'react'

import type { SessionImages } from '../../app/session-images'

export function SessionImagesPanel(shown: { readonly images: SessionImages; readonly target: number }): ReactNode {
  void shown
  return null
}
