/**
 * The address of the setup guide, inside a sentence that tells a person where KalaReach is installed
 * from.
 *
 * It is drawn as text that a person can select, so that the system's own long press copies it. It is
 * no link here: the install is done on the computer, and a link would open the guide on the phone.
 * A line ends first after the slash, where one `<wbr>` stands. Inside a part a line ends only where
 * that part alone is wider than the line, and then by the rule of the component's own class
 * (`overflow-wrap: anywhere` in `setup-guide-address.css`), which holds wherever a screen draws it,
 * so that nothing runs off the screen. A screen reader says it as words in the same way as a
 * service's address, and the slash as the word "slash".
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
