/**
 * The notices above a session on the phone (KR-REQ-13.02).
 *
 * The notice that the phone is out of contact stands first and whole, whatever else is standing, and
 * is never behind the control that shows the rest. The stack's one live region says each notice once
 * as it arrives, the notices that the fold hides included.
 */

import { type ReactNode } from 'react'
import { describe, expect, it } from 'vitest'
import { act, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

import { Banner } from '../../src/components/ui'
import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { FakeDraftStore } from '../../src/host/fake-drafts'
import type { SessionStanding } from '../../src/host/port'
import { MobileSession } from '../../src/mobile/views/MobileSession'
import { useLifecycle } from '../../src/mobile/useLifecycle'
import { BannerStack } from '../../src/mobile/session/BannerStack'

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const SHARE = '5d0e2a40-77aa-4b2c-9d3e-000000000901'
const LOST = 'Not in contact with this host'
const NOT_KEPT = 'This device will not keep what you write'

/** The words the stack's live region holds, one entry for each notice it said. */
function said(): readonly string[] {
  return Array.from(document.querySelectorAll('.ms-banners [data-announcements] p')).map(
    (each) => each.textContent ?? ''
  )
}

/** The notice whose title is `title`, as the page draws it. */
function noticeOf(title: string): Element | null {
  return screen.getByText(title).closest('.banner')
}

/** The session screen as the phone's shell renders it, out of contact with its host. */
function OutOfContact(): ReactNode {
  const lifecycle = useLifecycle(null)
  return (
    <MobileSession
      sessionId={SESSION_MAIN}
      grantId={SHARE}
      surface="ios"
      lifecycle={lifecycle}
      initialPane="semantic"
      connected={false}
      onBack={() => undefined}
    />
  )
}

/** A standing the host reports for a share that holds the session's view and its prompts. */
const OPEN: SessionStanding = {
  state: 'open',
  via: 'share',
  grant_id: SHARE,
  actions: ['session.view', 'agent.prompt'],
  includes_live_screen: true,
  history_from_ms: null,
  ends_at_ms: null
}

describe('the notice of lost contact stands first and whole', () => {
  it('is outside the fold, with other notices standing, and the control counts only the others', async () => {
    const person = userEvent.setup()
    const drafts = new FakeDraftStore()
    drafts.refuseSaves({ code: 'STORAGE_UNAVAILABLE', message: 'the disk is full' })
    const { port, controls } = fakeHost({ drafts })
    controls.standings.answerOpens(SESSION_MAIN, OPEN)
    render(
      <AppProvider port={port}>
        <OutOfContact />
      </AppProvider>
    )
    await person.type(await screen.findByLabelText('Message this session'), 'a')
    await screen.findByText(NOT_KEPT)
    act(() => {
      controls.standings.say(SESSION_MAIN, { state: 'ended', reason: 'revoked' })
    })
    await screen.findByTestId('standing-banner')

    const lost = await screen.findByText(LOST)
    const notice = noticeOf(LOST)
    // Its place first: the stack's own slot for it, not a child of the list that the fold shortens.
    expect(notice?.parentElement?.className).toBe('ms-banners-lead')
    expect(notice?.hasAttribute('data-rest')).toBe(false)
    expect(lost.closest('.ms-banners-list')).toBeNull()
    // Whole: its sentence and the next step that it names are all there.
    expect(notice?.textContent).toContain(
      'Its processes may still be running. Check that the computer is on and online. To find the cause, run kr doctor on that computer.'
    )
    // The other notices stand in the list: the first shows and each of the rest is behind the fold. The
    // control that shows the rest counts the notices behind the fold, and the lost-contact notice is
    // not one of them: with every other notice listed, one fewer than the list holds is behind.
    const listed = () => document.querySelectorAll('.ms-banners-list > .banner').length
    const behind = () => document.querySelectorAll('.ms-banners-list > [data-rest]').length
    await waitFor(() => {
      expect(listed()).toBeGreaterThanOrEqual(2)
      expect(behind()).toBe(listed() - 1)
    })
    const control = await screen.findByRole('button', { name: /, notices$/ })
    expect(control.textContent).toBe(`${String(behind())} more`)
    // And first: it comes before the standing notice and the one about drafts.
    const standing = screen.getByTestId('standing-banner')
    expect(notice?.compareDocumentPosition(standing)).toBe(Node.DOCUMENT_POSITION_FOLLOWING)
    expect(notice?.compareDocumentPosition(noticeOf(NOT_KEPT) as Element)).toBe(Node.DOCUMENT_POSITION_FOLLOWING)
  })
})

describe("the stack's one live region", () => {
  function Notices({ both }: { readonly both: boolean }): ReactNode {
    return (
      <BannerStack>
        <Banner tone="warning" title="First notice" detail="It stands first." />
        {both ? <Banner tone="warning" title="Second notice" detail="It arrives behind the first." /> : null}
      </BannerStack>
    )
  }

  it('says a notice that arrives folded once, though the fold hides it', async () => {
    const { rerender } = render(<Notices both={false} />)
    rerender(<Notices both />)
    await waitFor(() => {
      expect(said().filter((words) => words.startsWith('Second notice'))).toEqual([
        'Second notice. It arrives behind the first.'
      ])
    })
    // The second notice is out of sight under the fold, and the region that said it is in the page.
    expect(noticeOf('Second notice')?.hasAttribute('data-rest')).toBe(true)
    expect(document.querySelector('.ms-banners [data-announcements]')?.getAttribute('aria-live')).toBe('polite')
  })
})

describe("a notice's title and its detail are two words apart", () => {
  const DETAIL = '1 action with no confirmed outcome. Nothing was sent again.'

  it('keeps a space between them in the text of the one-line form, and says them once', async () => {
    render(
      <BannerStack>
        <Banner tone="warning" title="Started" detail={DETAIL} />
      </BannerStack>
    )
    const words = document.querySelector('.ms-banners-list > .banner > .spacer')
    expect(words?.textContent).toBe(`Started ${DETAIL}`)
    expect(words?.querySelector('strong')?.textContent).toBe('Started')
    await waitFor(() => {
      expect(said()).toEqual([`Started. ${DETAIL}`])
    })
  })

  it("keeps the same space in the notice that says a session's opening is over, and says it as it did", async () => {
    const { port, controls } = fakeHost()
    controls.standings.answerOpens(SESSION_MAIN, OPEN)
    render(
      <AppProvider port={port}>
        <OutOfContact />
      </AppProvider>
    )
    await screen.findByLabelText('Message this session')
    act(() => {
      controls.standings.say(SESSION_MAIN, { state: 'closed' })
    })
    const standing = await screen.findByTestId('standing-banner')
    const words = standing.querySelector('.spacer')
    const title = 'This session has closed'
    const detail = /^What you read is still here, and nothing more can be sent\. Heard at .+\.$/
    expect(words?.querySelector('strong')?.textContent).toBe(title)
    // The text a copy takes: the title, one space, and the detail.
    expect(words?.textContent?.startsWith(`${title} `)).toBe(true)
    expect(words?.textContent?.slice(title.length + 1)).toMatch(detail)
    // What a screen reader is told is the title as a sentence and the detail, as before.
    const spoken = screen.getByTestId('standing-status').textContent ?? ''
    expect(spoken.startsWith(`${title}. `)).toBe(true)
    expect(spoken.slice(title.length + 2)).toMatch(detail)
  })
})
