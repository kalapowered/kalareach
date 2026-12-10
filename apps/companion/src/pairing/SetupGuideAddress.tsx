/**
 * The address of the setup guide, inside a sentence that tells a person where KalaReach is installed
 * from.
 *
 * It is drawn as text that a person can select, so that the system's own long press copies it: it is
 * no link, because the guide is a page for the computer and not for the phone. A line may end after
 * its slash and nowhere else, until one piece alone is wider than the line, where the page's last
 * rule, that a word may break anywhere, takes over and nothing runs off the screen. A screen reader
 * says it as words in the same way as a service's address, and the slash as the word "slash".
 */

import { Fragment, type ReactNode } from 'react'

import { spokenAddress } from '../components/ServiceAddress'
import { SETUP_GUIDE_ADDRESS } from './words'
import './setup-guide-address.css'

export function SetupGuideAddress(): ReactNode {
  const parts = SETUP_GUIDE_ADDRESS.split('/')
  return (
    <strong className="setup-guide-address">
      <span className="visually-hidden spoken-form">
        {parts.map((part) => spokenAddress(part)).join(' slash ')}
      </span>
      <span aria-hidden="true" data-testid="setup-guide-address">
        {parts.map((part, index) => (
          // The parts are positions in one address, and never reorder.
          <Fragment key={index}>
            {index > 0 ? (
              <>
                /<wbr aria-hidden="true" />
              </>
            ) : null}
            {part}
          </Fragment>
        ))}
      </span>
    </strong>
  )
}
