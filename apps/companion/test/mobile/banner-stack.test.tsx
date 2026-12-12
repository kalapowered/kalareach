/**
 * The notices above a session on the phone (KR-REQ-13.02).
 *
 * The notice that the phone is out of contact stands first, whatever else is standing, and is never
 * behind the control that shows the rest: whole in the open form, its title in the closed row. A stack
 * with exactly one notice shows it whole, with its own controls and no control of the stack, and it ends
 * with `Less` only where the notice is taller than the stack's box. Two or more notices are closed to one
 * row, which draws the first notice alone with the control, until the person opens them; the form follows
 * the count, and the focus moves where a change takes the control that has it. The stack shows nothing and is
 * inert where its box holds less than one whole closed row, and it is a region only where it is open and has
 * a range to scroll. The stack's one live region says each notice once as it arrives, the notices that the
 * closed row hides included, and a standing notice's words are said from outside what the row hides.
 */

import { createRef, useLayoutEffect, useRef, type ReactNode, type RefObject } from 'react'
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

/** The most that a case waits for a drawing of the stack that follows a change: the stack draws it within one commit. */
const WAIT_MS = 3000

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

  const whole = () => document.querySelector('.ms-banners')?.hasAttribute('data-open')

  it('is a single notice with a detail whole, with its own controls and no stack control', async () => {
    render(
      <Stack>
        <Banner tone="warning" title="A title" detail="With its detail." />
      </Stack>
    )
    await screen.findByText('A title')
    expect(whole()).toBe(true)
    expect(control()).toBeNull()
  })

  it('is a single notice with a control of its own whole, with that control reached and no stack control', async () => {
    render(
      <Stack>
        <Banner tone="warning" title="A title" detail="" action={<button type="button">{NOTICE_CONTROL}</button>} />
      </Stack>
    )
    expect((await screen.findByRole('button', { name: NOTICE_CONTROL })).textContent).toBe(NOTICE_CONTROL)
    expect(whole()).toBe(true)
    expect(control()).toBeNull()
  })

  it('is the notice of lost contact alone whole, with no stack control', async () => {
    render(<Stack lead={<Banner tone="danger" title={LOST} detail="Check the computer." />} />)
    await screen.findByText(LOST)
    expect(whole()).toBe(true)
    expect(control()).toBeNull()
  })

  it('ends a person’s opening when the count falls to one, so that a notice that comes later arrives closed', async () => {
    // A click that takes no focus: the focus rule of a stack that holds it is its own case below.
    const { rerender } = render(
      <Stack>
        <Banner tone="warning" title="First notice" detail="It stands first." />
        <Banner tone="warning" title="Second notice" detail="It is behind." />
      </Stack>
    )
    fireEvent.click(await screen.findByRole('button', { name: '1 more, notices' }))
    expect(whole()).toBe(true)
    rerender(
      <Stack>
        <Banner tone="warning" title="First notice" detail="" />
      </Stack>
    )
    await waitFor(() => {
      expect(control()).toBeNull()
    })
    // The one notice is whole again, and the opening that the person made is over.
    expect(whole()).toBe(true)
    rerender(
      <Stack>
        <Banner tone="warning" title="First notice" detail="" />
        <Banner tone="warning" title="Later notice" detail="It comes second." />
      </Stack>
    )
    expect(await screen.findByRole('button', { name: '1 more, notices' })).toBeTruthy()
    expect(whole()).toBe(false)
  })
})

/**
 * The geometry that a page with no layout lacks, for the stack alone: the height of its box, how tall the notices
 * are, and how tall one closed row is. The control is that tall and adds it to the stack's scroll height while it
 * stands, and the box that draws the notices is that tall where the stack is closed. A box with a height is drawn; a
 * page without layout has no box to read. While the stack's drawn count is zero its box is one pixel tall, as the style
 * file draws it. Every part inside the stack has a rectangle (an inert part keeps its layout), so a control of the stack
 * is drawn unless an inert part holds it.
 */
function lay(height: number, content: number, row = 0): void {
  const stack = (element: Element): boolean => element.classList.contains('ms-banners')
  const boxHeight = (element: Element): number => (element.getAttribute('data-count') === '0' ? 1 : height)
  const rect = (element: Element): DOMRect => {
    const own = stack(element)
      ? boxHeight(element)
      : element.classList.contains('ms-banners-list')
        ? content
        : element.classList.contains('ms-banners-toggle') || element.classList.contains('ms-banners-notices')
          ? row
          : 0
    return { x: 0, y: 0, left: 0, top: 0, right: 0, bottom: own, width: 0, height: own, toJSON: () => ({}) }
  }
  vi.spyOn(Element.prototype, 'getBoundingClientRect').mockImplementation(function (this: Element) {
    return rect(this)
  })
  vi.spyOn(Element.prototype, 'getClientRects').mockImplementation(function (this: Element) {
    // Every part of the stack has a rectangle, as it has where it is drawn and where its part is inert (inert leaves the layout alone).
    return (this.closest('.ms-banners') === null ? [] : [rect(this)]) as unknown as DOMRectList
  })
  vi.spyOn(Element.prototype, 'clientHeight', 'get').mockImplementation(function (this: Element) {
    return stack(this) ? boxHeight(this) : 0
  })
  vi.spyOn(Element.prototype, 'scrollHeight', 'get').mockImplementation(function (this: Element) {
    return stack(this) ? content + (this.querySelector('.ms-banners-toggle') === null ? 0 : row) : 0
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
    // A person opens the stack where it has room: where it has none its control is not drawn. The stack then loses its room.
    lay(40, 120)
    render(<Notices />)
    await person.click(await screen.findByRole('button', { name: '1 more, notices' }))
    await screen.findByRole('button', { name: 'Less, notices' })
    lay(0, 120)
    fireEvent.scroll(stack())
    // The no-room form draws none of the notices, the control among them. The control is out of the query because the
    // part that holds it is inert, which the case reads on the attribute itself: the query alone would pass or fail by
    // whether this run applies the style sheet that hides inert content.
    expect(drawn().hasAttribute('inert')).toBe(true)
    expect(screen.queryByRole('button', { name: 'Less, notices' })).toBeNull()
    expect(stack().hasAttribute('role')).toBe(false)
    expect(stack().hasAttribute('tabindex')).toBe(false)
  })

  const toggle = () => document.querySelector('.ms-banners-toggle')

  it('is the no-room form, closed, where its box holds less than one whole closed row', async () => {
    lay(30, 120, 44)
    render(<Notices />)
    await waitFor(
      () => {
        expect(toggle()).not.toBeNull()
      },
      { timeout: WAIT_MS }
    )
    expect(drawn().hasAttribute('inert')).toBe(true)
    expect(stack().hasAttribute('tabindex')).toBe(false)
    // A box that holds the whole row shows it.
    lay(44, 120, 44)
    fireEvent.scroll(stack())
    expect(drawn().hasAttribute('inert')).toBe(false)
  })

  function Single(): ReactNode {
    return (
      <BannerStack>
        <Banner tone="warning" title="Only notice" detail="It has its words." action={<button type="button">Dismiss</button>} />
      </BannerStack>
    )
  }

  it('is the region Notices with a tab stop, and its one notice ends with Less, where that notice is taller than its box', async () => {
    lay(40, 120)
    render(<Single />)
    const less = await screen.findByRole('button', { name: 'Less, notices' })
    expect(less.textContent).toBe('Less')
    expect(less.getAttribute('aria-expanded')).toBe('true')
    expect(stack().getAttribute('role')).toBe('region')
    expect(stack().getAttribute('aria-label')).toBe('Notices')
    expect(stack().getAttribute('tabindex')).toBe('0')
    expect(stack().hasAttribute('data-below')).toBe(true)
  })

  it('is the no-room form, whole, where its box holds less than one whole closed row, though its notice is taller than the box', async () => {
    lay(30, 120, 44)
    render(<Single />)
    await waitFor(
      () => {
        expect(toggle()).not.toBeNull()
      },
      { timeout: WAIT_MS }
    )
    expect(drawn().hasAttribute('inert')).toBe(true)
    expect(stack().hasAttribute('role')).toBe(false)
    expect(stack().hasAttribute('tabindex')).toBe(false)
    lay(44, 120, 44)
    fireEvent.scroll(stack())
    expect(drawn().hasAttribute('inert')).toBe(false)
    expect(stack().getAttribute('role')).toBe('region')
  })

  it('has no Less and is no region where its one notice fits its box', async () => {
    lay(100, 100)
    render(<Single />)
    expect(await screen.findByRole('button', { name: 'Dismiss' })).toBeTruthy()
    expect(screen.queryByRole('button', { name: /, notices$/ })).toBeNull()
    expect(stack().hasAttribute('role')).toBe(false)
    expect(stack().hasAttribute('tabindex')).toBe(false)
  })

  it('has no stack control once the room grew until its one notice alone fits, though the notice with its control would not', async () => {
    lay(60, 100, 44)
    render(<Single />)
    expect(await screen.findByRole('button', { name: 'Less, notices' })).toBeTruthy()
    lay(110, 100, 44)
    fireEvent.scroll(stack())
    await waitFor(
      () => {
        expect(screen.queryByRole('button', { name: /, notices$/ })).toBeNull()
      },
      { timeout: WAIT_MS }
    )
    expect(stack().hasAttribute('role')).toBe(false)
    expect(stack().hasAttribute('tabindex')).toBe(false)
  })

  it('ends a notice that is only a title with Less where that notice is taller than its box', async () => {
    lay(60, 100, 44)
    render(
      <BannerStack>
        <Banner tone="warning" title="Only a title" detail="" />
      </BannerStack>
    )
    const less = await screen.findByRole('button', { name: 'Less, notices' })
    expect(less.getAttribute('aria-expanded')).toBe('true')
  })

  it('closes its one notice to the row with Less, which then has Details, and Details opens it again', async () => {
    const person = userEvent.setup()
    lay(40, 120)
    render(<Single />)
    await person.click(await screen.findByRole('button', { name: 'Less, notices' }))
    expect(stack().hasAttribute('data-open')).toBe(false)
    expect(stack().hasAttribute('role')).toBe(false)
    const details = await screen.findByRole('button', { name: 'Details, notices' })
    expect(details.textContent).toBe('Details')
    expect(details.getAttribute('aria-expanded')).toBe('false')
    await person.click(details)
    expect(stack().hasAttribute('data-open')).toBe(true)
    expect(await screen.findByRole('button', { name: 'Less, notices' })).toBeTruthy()
    expect(stack().getAttribute('role')).toBe('region')
  })
})

/** The notices `shown` (by title), each with a control of its own, and the target outside the stack, if the session has one. */
function Pile({ shown, fallback }: { readonly shown: readonly string[]; readonly fallback?: RefObject<HTMLElement | null> }): ReactNode {
  return (
    <BannerStack fallback={fallback}>
      {shown.map((title) => (
        <Banner
          key={title}
          tone="warning"
          title={title}
          detail={`${title} has its words.`}
          action={<button type="button">{`Act on ${title}`}</button>}
        />
      ))}
    </BannerStack>
  )
}

describe('the form follows the count, and the focus moves where a change takes the control that has it', () => {
  const stack = () => document.querySelector('.ms-banners') as HTMLElement
  const whole = () => stack().hasAttribute('data-open')
  const control = (name: string) => screen.findByRole('button', { name })

  it('closes to its row when a second notice arrives over a whole one, and is whole again when one remains', async () => {
    const { rerender } = render(<Pile shown={['First']} />)
    expect(whole()).toBe(true)
    expect(screen.queryByRole('button', { name: /, notices$/ })).toBeNull()
    rerender(<Pile shown={['First', 'Second']} />)
    expect(await control('1 more, notices')).toBeTruthy()
    expect(whole()).toBe(false)
    rerender(<Pile shown={['First']} />)
    await waitFor(() => {
      expect(screen.queryByRole('button', { name: /, notices$/ })).toBeNull()
    })
    expect(whole()).toBe(true)
  })

  it('keeps a person’s opening of several notices while the count stays above one', async () => {
    const { rerender } = render(<Pile shown={['First', 'Second', 'Third']} />)
    fireEvent.click(await control('2 more, notices'))
    expect(whole()).toBe(true)
    rerender(<Pile shown={['First', 'Second']} />)
    expect(await control('Less, notices')).toBeTruthy()
    expect(whole()).toBe(true)
  })

  it('is opened, not closed, by a notice that arrives while the focus is on a control of the whole one', async () => {
    const { rerender } = render(<Pile shown={['First']} />)
    const act1 = await control('Act on First')
    act(() => {
      act1.focus()
    })
    rerender(<Pile shown={['First', 'Second']} />)
    expect(await control('Less, notices')).toBeTruthy()
    expect(whole()).toBe(true)
    expect(document.activeElement).toBe(act1)
  })

  it('is opened by a notice that arrives while the focus is on the control of a closed stack', async () => {
    const { rerender } = render(<Pile shown={['First', 'Second']} />)
    const toggle = await control('1 more, notices')
    act(() => {
      toggle.focus()
    })
    rerender(<Pile shown={['First', 'Second', 'Third']} />)
    expect(await control('Less, notices')).toBe(toggle)
    expect(whole()).toBe(true)
    expect(document.activeElement).toBe(toggle)
  })

  it('moves the focus to the first notice, which is no tab stop, when a fall to one notice removes the stack’s control', async () => {
    const { rerender } = render(<Pile shown={['First', 'Second']} />)
    const toggle = await control('1 more, notices')
    fireEvent.click(toggle)
    act(() => {
      toggle.focus()
    })
    rerender(<Pile shown={['First']} />)
    await waitFor(() => {
      expect(toggle.isConnected).toBe(false)
    })
    const first = screen.getByText('First').closest('.banner')
    await waitFor(() => {
      expect(document.activeElement).toBe(first)
    })
    expect(first?.getAttribute('tabindex')).toBe('-1')
  })

  it('moves the focus to the first notice when the notice that held the focus goes', async () => {
    const { rerender } = render(<Pile shown={['First', 'Second']} />)
    fireEvent.click(await control('1 more, notices'))
    const own = screen.getByText('Act on Second')
    act(() => {
      own.focus()
    })
    rerender(<Pile shown={['First']} />)
    const first = screen.getByText('First').closest('.banner')
    await waitFor(() => {
      expect(document.activeElement).toBe(first)
    })
    expect(first?.getAttribute('tabindex')).toBe('-1')
  })

  it('leaves the focus where the person put it when it was not in the stack', async () => {
    const { rerender } = render(
      <>
        <input aria-label="Elsewhere" />
        <Pile shown={['First', 'Second']} />
      </>
    )
    fireEvent.click(await control('1 more, notices'))
    const elsewhere = screen.getByLabelText('Elsewhere')
    act(() => {
      elsewhere.focus()
    })
    rerender(
      <>
        <input aria-label="Elsewhere" />
        <Pile shown={['First']} />
      </>
    )
    await waitFor(() => {
      expect(screen.queryByRole('button', { name: /, notices$/ })).toBeNull()
    })
    expect(document.activeElement).toBe(elsewhere)
  })

  /** The session's own target outside the stack. */
  const outside = createRef<HTMLDivElement>()
  function Session({ shown }: { readonly shown: readonly string[] }): ReactNode {
    return (
      <>
        <div ref={outside} tabIndex={-1} data-testid="outside" />
        <Pile shown={shown} fallback={outside} />
      </>
    )
  }

  /** The layout's observers, which a case calls itself where the box changes (a keyboard, the foot, the group). */
  function watchSizes(): () => void {
    const calls: Array<() => void> = []
    vi.stubGlobal(
      'ResizeObserver',
      class {
        constructor(call: () => void) {
          calls.push(call)
        }
        observe = vi.fn()
        unobserve = vi.fn()
        disconnect = vi.fn()
      }
    )
    return () => {
      act(() => {
        calls.forEach((call) => {
          call()
        })
      })
    }
  }

  describe('where no part of the stack can take the focus', () => {
    afterEach(() => {
      vi.restoreAllMocks()
      vi.unstubAllGlobals()
    })

    it('moves the focus to the session’s target outside the stack when the stack turns inert under a focused control', async () => {
      const resized = watchSizes()
      lay(100, 80, 44)
      render(<Session shown={['First']} />)
      const own = await control('Act on First')
      act(() => {
        own.focus()
      })
      lay(0, 80, 44)
      resized()
      await waitFor(
        () => {
          expect(document.activeElement).toBe(outside.current)
        },
        { timeout: WAIT_MS }
      )
    })

    it('moves the focus to the session’s target outside the stack when the one notice goes under the focus', async () => {
      const { rerender } = render(<Session shown={['First']} />)
      const own = await control('Act on First')
      act(() => {
        own.focus()
      })
      rerender(<Session shown={[]} />)
      await waitFor(
        () => {
          expect(document.activeElement).toBe(outside.current)
        },
        { timeout: WAIT_MS }
      )
    })

    it('moves the focus to the first notice when the stack that held it stops being a region', async () => {
      const resized = watchSizes()
      lay(40, 120)
      render(<Session shown={['First']} />)
      await control('Less, notices')
      expect(stack().getAttribute('tabindex')).toBe('0')
      act(() => {
        stack().focus()
      })
      lay(200, 120)
      resized()
      const first = screen.getByText('First').closest('.banner')
      await waitFor(
        () => {
          expect(document.activeElement).toBe(first)
        },
        { timeout: WAIT_MS }
      )
      expect(stack().hasAttribute('tabindex')).toBe(false)
    })

    it('moves the focus to the first notice when the closed row hides the control that held it and does not remove it', async () => {
      lay(100, 80)
      render(<Session shown={['First', 'Second']} />)
      fireEvent.click(await control('1 more, notices'))
      const own = screen.getByText('Act on Second')
      act(() => {
        own.focus()
      })
      vi.spyOn(Element.prototype, 'getClientRects').mockImplementation(function (this: Element) {
        return (this === own ? [] : [{}]) as unknown as DOMRectList
      })
      fireEvent.click(await control('Less, notices'))
      const first = screen.getByText('First').closest('.banner')
      await waitFor(
        () => {
          expect(document.activeElement).toBe(first)
        },
        { timeout: WAIT_MS }
      )
      expect(own.isConnected).toBe(true)
    })

    it('keeps the first notice as the target where the stack has room, though the session has a target outside it', async () => {
      lay(100, 80, 44)
      const { rerender } = render(<Session shown={['First', 'Second']} />)
      fireEvent.click(await control('1 more, notices'))
      act(() => {
        screen.getByText('Act on Second').focus()
      })
      rerender(<Session shown={['First']} />)
      const first = screen.getByText('First').closest('.banner')
      await waitFor(
        () => {
          expect(document.activeElement).toBe(first)
        },
        { timeout: WAIT_MS }
      )
      expect(document.activeElement).not.toBe(outside.current)
    })

    /** A notice that takes the focus in the commit that draws it, as the standing banner does where the control it was on went off. */
    function Arrives({ shown }: { readonly shown: boolean }): ReactNode {
      const own = useRef<HTMLDivElement | null>(null)
      useLayoutEffect(() => {
        if (shown) own.current?.focus()
      }, [shown])
      return shown ? (
        <div ref={own} tabIndex={-1} data-testid="arrived">
          <Banner tone="warning" title="Arrived" detail="It takes the focus as it is drawn." />
        </div>
      ) : null
    }

    it('keeps the focus on a notice that takes it in the drawing that brings it, and reads no room from the empty box', async () => {
      // Each write of the notices' inert mark, with the count that the stack's box was drawn with.
      const marks: string[] = []
      const toggle = Object.getOwnPropertyDescriptor(Element.prototype, 'toggleAttribute')?.value as Element['toggleAttribute']
      vi.spyOn(Element.prototype, 'toggleAttribute').mockImplementation(function (this: Element, name: string, force?: boolean) {
        if (name === 'inert') marks.push(`${String(force)} at ${this.closest('.ms-banners')?.getAttribute('data-count') ?? 'none'}`)
        return toggle.call(this, name, force)
      })
      lay(100, 80, 44)
      // Each control that the stack draws at its end, named by its words, in any drawing: the drawing that brings the first
      // notice reads the empty box, and a notice that fits its box, as this one does, has no control.
      const ends: string[] = []
      const noted = (records: readonly MutationRecord[]): void => {
        for (const record of records) {
          for (const added of record.addedNodes) {
            if (!(added instanceof Element)) continue
            for (const each of added.matches('.ms-banners-toggle') ? [added] : added.querySelectorAll('.ms-banners-toggle')) {
              ends.push(each.textContent ?? '')
            }
          }
        }
      }
      const watch = new MutationObserver(noted)
      watch.observe(document.body, { childList: true, subtree: true })
      function Arrival({ arrives }: { readonly arrives: boolean }): ReactNode {
        return (
          <>
            <div ref={outside} tabIndex={-1} data-testid="outside" />
            <BannerStack fallback={outside}>
              <Arrives shown={arrives} />
            </BannerStack>
          </>
        )
      }
      const { rerender } = render(<Arrival arrives={false} />)
      expect(stack().getAttribute('data-count')).toBe('0')
      rerender(<Arrival arrives />)
      const arrived = screen.getByTestId('arrived')
      expect(document.activeElement).toBe(arrived)
      await waitFor(
        () => {
          expect(stack().getAttribute('data-count')).toBe('1')
        },
        { timeout: WAIT_MS }
      )
      noted(watch.takeRecords())
      watch.disconnect()
      // The stack's first marking of the arrival reads the empty box, one pixel tall, against a closed row of 44.
      expect(marks.filter((mark) => mark === 'true at 0')).toEqual([])
      // It does not judge the notice to overflow there either: the control named Less is never drawn for it.
      expect(ends, 'the controls that the stack drew at its end').toEqual([])
      expect(document.activeElement).toBe(arrived)
      expect(document.querySelector('.ms-banners-notices')?.hasAttribute('inert')).toBe(false)
    })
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

  it("says a standing notice's words once, from a status region outside what the closed row hides and what is inert", async () => {
    const { port, controls } = fakeHost()
    controls.standings.answerOpens(SESSION_MAIN, OPEN)
    render(
      <AppProvider port={port}>
        <OutOfContact />
      </AppProvider>
    )
    await screen.findByLabelText('Message this session')
    // The region is there before the words, so that its change is what a screen reader says.
    const status = screen.getByTestId('standing-status')
    expect(status.textContent).toBe('')
    act(() => {
      controls.standings.say(SESSION_MAIN, { state: 'closed' })
    })
    await screen.findByTestId('standing-banner')
    const title = 'This session has closed'
    await waitFor(() => {
      expect(screen.getByTestId('standing-status').textContent?.startsWith(`${title}. `)).toBe(true)
    })
    expect(screen.getByTestId('standing-status')).toBe(status)
    // It stands in the stack, outside the box that the closed row hides and that is inert at no height.
    expect(status.closest('.ms-banners')).not.toBeNull()
    expect(status.closest('.ms-banners-notices')).toBeNull()
    expect(status.closest('.ms-banners-list')).toBeNull()
    expect(status.closest('[inert]')).toBeNull()
    // Nothing else says them: one live region of the page holds the title.
    const speakers = Array.from(document.querySelectorAll('[aria-live], [role="status"]')).filter((each) =>
      (each.textContent ?? '').includes(title)
    )
    expect(speakers).toHaveLength(1)
    expect(speakers[0]).toBe(status)
  })
})

describe("a notice's title and its detail are two words apart", () => {
  const DETAIL = '1 action with no confirmed outcome. Nothing was sent again.'

  it('keeps a space between them in the text of the notice, and says them once', async () => {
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
