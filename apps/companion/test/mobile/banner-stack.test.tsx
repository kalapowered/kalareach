/**
 * The notices above a session on the phone (KR-REQ-13.02).
 *
 * The notice that the phone is out of contact stands first, whatever else is standing, and is never
 * behind the control that shows the rest: whole in the open form, its title in the closed row. The
 * closed row draws the first notice alone, with the control only where it hides something. The stack
 * has no height where the layout leaves it none, and then it shows nothing and is inert, and it is a
 * region only where it is open and has a range to scroll. The stack's one live region says each notice
 * once as it arrives, the notices that the closed row hides included.
 */

import { type ReactNode } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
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

describe('the notice of lost contact stands first; whole in the open form; its title in the closed row', () => {
  it('is the closed row, with other notices standing, and the control counts the others, all of them behind it', async () => {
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
    // The closed row: its title is the first notice's, and the notice is not behind the control.
    expect(lost.tagName).toBe('STRONG')
    expect(lost.textContent).toBe(LOST)
    expect(document.querySelector('.ms-banners')?.hasAttribute('data-open')).toBe(false)
    // The other notices stand in the list, every one of them behind the control: the notice of lost
    // contact is the first, so the list's first is not drawn beside it. The control counts them all.
    const listed = () => document.querySelectorAll('.ms-banners-list > .banner').length
    const behind = () => document.querySelectorAll('.ms-banners-list > [data-rest]').length
    await waitFor(() => {
      expect(listed()).toBeGreaterThanOrEqual(2)
      expect(behind()).toBe(listed())
    })
    const control = await screen.findByRole('button', { name: /, notices$/ })
    expect(control.textContent).toBe(`${String(behind())} more`)
    // And first: it comes before the standing notice and the one about drafts.
    const standing = screen.getByTestId('standing-banner')
    expect(notice?.compareDocumentPosition(standing)).toBe(Node.DOCUMENT_POSITION_FOLLOWING)
    expect(notice?.compareDocumentPosition(noticeOf(NOT_KEPT) as Element)).toBe(Node.DOCUMENT_POSITION_FOLLOWING)
    // Whole in the open form: its sentence and the next step that it names are all there.
    await person.click(control)
    expect(document.querySelector('.ms-banners')?.hasAttribute('data-open')).toBe(true)
    expect(control.textContent).toBe('Less')
    expect(notice?.textContent).toContain(
      'Its processes may still be running. Check that the computer is on and online. To find the cause, run kr doctor on that computer.'
    )
  })
})

describe('the closed row draws the first notice alone, and the control shows only where it hides something', () => {
  const NOTICE_CONTROL = 'Dismiss'

  function Stack({ children, lead }: { readonly children?: ReactNode; readonly lead?: ReactNode }): ReactNode {
    return <BannerStack lead={lead}>{children}</BannerStack>
  }

  const control = () => screen.queryByRole('button', { name: /, notices$/ })
  const rest = () => Array.from(document.querySelectorAll('.ms-banners-list > .banner')).map((each) => each.hasAttribute('data-rest'))

  it('draws the first of the list, and the others are behind the control, which counts them', async () => {
    render(
      <Stack>
        <Banner tone="warning" title="First notice" detail="It stands first." />
        <Banner tone="warning" title="Second notice" detail="It is behind." />
        <Banner tone="accent" title="Third notice" detail="It is behind too." />
      </Stack>
    )
    await waitFor(() => {
      expect(rest()).toEqual([false, true, true])
    })
    expect(control()?.textContent).toBe('2 more')
    expect(control()?.getAttribute('aria-label')).toBe('2 more, notices')
  })

  it('draws the notice of lost contact as the first, with every notice of the list behind the control', async () => {
    render(
      <Stack lead={<Banner tone="danger" title={LOST} detail="Check the computer." />}>
        <Banner tone="warning" title="Listed notice" detail="It is behind." />
      </Stack>
    )
    await waitFor(() => {
      expect(rest()).toEqual([true])
    })
    expect(control()?.textContent).toBe('1 more')
  })

  it('has no control for a single notice that is only a title', async () => {
    render(
      <Stack>
        <Banner tone="warning" title="Only a title" detail="" />
      </Stack>
    )
    await screen.findByText('Only a title')
    expect(control()).toBeNull()
  })

  it('has the control Details for a single notice with a detail', async () => {
    render(
      <Stack>
        <Banner tone="warning" title="A title" detail="With its detail." />
      </Stack>
    )
    expect((await screen.findByRole('button', { name: 'Details, notices' })).textContent).toBe('Details')
  })

  it('has the control Details for a single notice that has a control of its own', async () => {
    render(
      <Stack>
        <Banner tone="warning" title="A title" detail="" action={<button type="button">{NOTICE_CONTROL}</button>} />
      </Stack>
    )
    expect((await screen.findByRole('button', { name: 'Details, notices' })).textContent).toBe('Details')
  })

  it('has the control Details for the notice of lost contact alone', async () => {
    render(<Stack lead={<Banner tone="danger" title={LOST} detail="Check the computer." />} />)
    expect((await screen.findByRole('button', { name: 'Details, notices' })).textContent).toBe('Details')
  })

  it('closes when the control goes, so that a notice that comes later does not arrive open', async () => {
    const person = userEvent.setup()
    const { rerender } = render(
      <Stack>
        <Banner tone="warning" title="First notice" detail="It stands first." />
        <Banner tone="warning" title="Second notice" detail="It is behind." />
      </Stack>
    )
    await person.click(await screen.findByRole('button', { name: '1 more, notices' }))
    expect(document.querySelector('.ms-banners')?.hasAttribute('data-open')).toBe(true)
    rerender(
      <Stack>
        <Banner tone="warning" title="First notice" detail="" />
      </Stack>
    )
    await waitFor(() => {
      expect(control()).toBeNull()
    })
    expect(document.querySelector('.ms-banners')?.hasAttribute('data-open')).toBe(false)
  })
})

/**
 * The geometry that a page with no layout lacks, for the stack's own box alone: its height, and how tall its
 * content is. A box with a height is drawn; a page without layout has no box to read.
 */
function lay(height: number, content: number): void {
  const stack = (element: Element): boolean => element.classList.contains('ms-banners')
  const rect = (element: Element): DOMRect => {
    const own = stack(element) ? height : 0
    return { x: 0, y: 0, left: 0, top: 0, right: 0, bottom: own, width: 0, height: own, toJSON: () => ({}) }
  }
  vi.spyOn(Element.prototype, 'getBoundingClientRect').mockImplementation(function (this: Element) {
    return rect(this)
  })
  vi.spyOn(Element.prototype, 'getClientRects').mockImplementation(function (this: Element) {
    return (stack(this) ? [rect(this)] : []) as unknown as DOMRectList
  })
  vi.spyOn(Element.prototype, 'clientHeight', 'get').mockImplementation(function (this: Element) {
    return stack(this) ? height : 0
  })
  vi.spyOn(Element.prototype, 'scrollHeight', 'get').mockImplementation(function (this: Element) {
    return stack(this) ? content : 0
  })
}

describe('the stack with no height shows nothing and is inert, and it is a region only where it scrolls', () => {
  afterEach(() => {
    vi.restoreAllMocks()
  })

  function Notices(): ReactNode {
    return (
      <BannerStack>
        <Banner tone="warning" title="First notice" detail="It stands first." />
        <Banner tone="warning" title="Second notice" detail="It is behind." />
      </BannerStack>
    )
  }

  const stack = () => document.querySelector('.ms-banners') as HTMLElement
  const drawn = () => document.querySelector('.ms-banners-notices') as HTMLElement

  it('is inert with no tab stop where the layout leaves it no height, and its live region, outside it, still speaks', async () => {
    lay(0, 120)
    render(<Notices />)
    expect(drawn().hasAttribute('inert')).toBe(true)
    expect(stack().hasAttribute('tabindex')).toBe(false)
    expect(stack().hasAttribute('role')).toBe(false)
    const region = document.querySelector('.ms-banners [data-announcements]')
    expect(region).not.toBeNull()
    expect(region?.closest('[inert]')).toBeNull()
    await waitFor(() => {
      expect(said()).toEqual(['First notice. It stands first.', 'Second notice. It is behind.'])
    })
    // The notices come back when the room does.
    lay(80, 80)
    fireEvent.scroll(stack())
    expect(drawn().hasAttribute('inert')).toBe(false)
  })

  it('is not inert where the page has no layout to read', () => {
    render(<Notices />)
    expect(drawn().hasAttribute('inert')).toBe(false)
  })

  it('is no region as the closed row, even where its content runs past its box', async () => {
    lay(40, 120)
    render(<Notices />)
    await screen.findByRole('button', { name: '1 more, notices' })
    expect(stack().hasAttribute('role')).toBe(false)
    expect(stack().hasAttribute('tabindex')).toBe(false)
    expect(stack().hasAttribute('data-below')).toBe(false)
  })

  it('is a region with its name and a tab stop where it is open, has a height and scrolls', async () => {
    const person = userEvent.setup()
    lay(40, 120)
    render(<Notices />)
    await person.click(await screen.findByRole('button', { name: '1 more, notices' }))
    expect(stack().getAttribute('role')).toBe('region')
    expect(stack().getAttribute('aria-label')).toBe('Notices')
    expect(stack().getAttribute('tabindex')).toBe('0')
    expect(stack().hasAttribute('data-below')).toBe(true)
    expect(stack().hasAttribute('data-above')).toBe(false)
    // At its end only the upper edge stands.
    stack().scrollTop = 80
    fireEvent.scroll(stack())
    expect(stack().hasAttribute('data-above')).toBe(true)
    expect(stack().hasAttribute('data-below')).toBe(false)
  })

  it('is no region where it is open and holds all its notices', async () => {
    const person = userEvent.setup()
    lay(100, 100)
    render(<Notices />)
    await person.click(await screen.findByRole('button', { name: '1 more, notices' }))
    expect(stack().hasAttribute('role')).toBe(false)
    expect(stack().hasAttribute('tabindex')).toBe(false)
  })

  it('is no region where it is open and has no height', async () => {
    const person = userEvent.setup()
    lay(0, 120)
    render(<Notices />)
    await person.click(await screen.findByRole('button', { name: '1 more, notices' }))
    expect(stack().hasAttribute('role')).toBe(false)
    expect(stack().hasAttribute('tabindex')).toBe(false)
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
