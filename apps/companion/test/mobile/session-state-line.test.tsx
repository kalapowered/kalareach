/**
 * The line that says what became of the newest send: where it stands in the page's tree (above the composer's line in
 * the conversation, in the group above the field under the terminal) and when it is not drawn, which the page says by
 * `data-away` on the line (the style puts the words of such a line away and keeps them in the page): in the composer's
 * short form while a reason stands above the row, and in the session's low-room state.
 */

import { type ReactNode } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { act, cleanup, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { SETTLE_MS } from '../../src/mobile/session/settle'
import { MobileSession } from '../../src/mobile/views/MobileSession'
import { useLifecycle } from '../../src/mobile/useLifecycle'

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
// The most that a case waits for a sheet's leave to end, which gives the focus back.
const LEAVE_MS = 3000

function OnSession({ sessionId }: { readonly sessionId: string }): ReactNode {
  const lifecycle = useLifecycle(null)
  return (
    <MobileSession
      sessionId={sessionId}
      surface="ios"
      lifecycle={lifecycle}
      connected={true}
      onBack={() => undefined}
    />
  )
}

afterEach(() => {
  vi.useRealTimers()
  cleanup()
})

type Host = ReturnType<typeof fakeHost>
type Person = ReturnType<typeof userEvent.setup>

/** Opens the session once its conversation has been read. */
async function open(): Promise<{ host: Host; person: Person }> {
  const host = fakeHost()
  const person = userEvent.setup()
  render(
    <AppProvider port={host.port}>
      <OnSession sessionId={SESSION_MAIN} />
    </AppProvider>
  )
  await screen.findByText('Looking into why the reconnect test is flaky.')
  return { host, person }
}

/** Lets the time that a control keeps its place after a change pass, so that a press on it is taken. */
async function afterSettleTime(): Promise<void> {
  await act(async () => {
    await new Promise<void>((done) => setTimeout(done, SETTLE_MS + 50))
  })
}

/** Writes a word in the field and sends it; the line of its state is in the page when this returns. */
async function sendWord(person: Person): Promise<HTMLElement> {
  await person.type(screen.getByLabelText('Message this session'), 'ls')
  await afterSettleTime()
  await person.click(screen.getByRole('button', { name: 'Send' }))
  return screen.findByTestId('send-state')
}

/**
 * jsdom lays nothing out: a window 800 pixels high and a session that ends 90 pixels above its bottom stand for the
 * screen, so that a cover of 300 pixels is a keyboard. The returned function puts everything back.
 */
function standInScreen(): () => void {
  const innerHeight = Object.getOwnPropertyDescriptor(window, 'innerHeight')
  Object.defineProperty(window, 'innerHeight', { configurable: true, value: 800 })
  const rects = vi.spyOn(Element.prototype, 'getBoundingClientRect').mockImplementation(function (this: Element) {
    return this.classList.contains('m-session') ? DOMRect.fromRect({ x: 0, y: 100, width: 390, height: 610 }) : new DOMRect()
  })
  return () => {
    rects.mockRestore()
    document.documentElement.style.removeProperty('--keyboard')
    if (innerHeight === undefined) Reflect.deleteProperty(window, 'innerHeight')
    else Object.defineProperty(window, 'innerHeight', innerHeight)
  }
}

function sessionElement(): HTMLElement {
  const session = document.querySelector<HTMLElement>('.m-session')
  if (session === null) throw new Error('no session is drawn')
  return session
}

/**
 * Makes the stand-in screen a low window: it is low when the session shows fewer lines of the field's text than the style's
 * room says, and 40 lines of 20 pixels are more than the 610 pixels of the session.
 */
function putInLowRoom(): void {
  const session = sessionElement()
  session.style.setProperty('--composer-low-room', '40')
  screen.getByLabelText('Message this session').style.lineHeight = '20px'
  Object.defineProperty(session, 'clientHeight', { configurable: true, value: 610 })
  act(() => {
    window.dispatchEvent(new Event('resize'))
  })
}

describe('the state line of the newest send', () => {
  it("stands above the composer's line in the conversation and in the group above the field under the terminal", async () => {
    const { person } = await open()
    const line = await sendWord(person)
    const composerLine = document.querySelector('.ms-composer-line')
    expect(composerLine, "the composer's line is drawn").not.toBeNull()
    expect(line.nextElementSibling, "the composer's line follows the state line").toBe(composerLine)
    expect(line.previousElementSibling?.classList.contains('ms-compose-above'), 'the group above the field stands before it').toBe(
      true
    )
    expect(line.closest('.m-composer'), 'it stands in the foot with the composer').not.toBeNull()
    expect(line.closest('.ms-above'), "it is not in the terminal view's group").toBeNull()

    await person.click(screen.getByRole('tab', { name: 'Terminal' }))
    await waitFor(() => {
      expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
    })
    const under = screen.getByTestId('send-state')
    const group = under.closest('.ms-above')
    expect(group, "the line stands in the terminal view's group").not.toBeNull()
    expect(group?.nextElementSibling?.classList.contains('m-composer'), 'the group stands over the foot').toBe(true)
    expect(under, "the terminal view's group draws the line").not.toHaveAttribute('data-away')
  })

  it('is put away in the short form while a reason stands above the row, and is drawn in the whole form', async () => {
    const restore = standInScreen()
    try {
      const { host, person } = await open()
      host.controls.leaveNextSendUnconfirmed()
      const line = await sendWord(person)
      await screen.findByText(/no confirmed outcome yet/)
      expect(line, 'the whole form draws the reason and the line').not.toHaveAttribute('data-away')

      act(() => {
        document.documentElement.style.setProperty('--keyboard', '300px')
      })
      await waitFor(() => {
        expect(sessionElement()).toHaveAttribute('data-keyboard')
      })
      await waitFor(() => {
        expect(screen.getByTestId('send-state'), 'the short form puts the line away: the reason stands above the row').toHaveAttribute(
          'data-away',
          ''
        )
      })
      expect(screen.getByTestId('send-state').textContent, 'its words stay in the page').not.toBe('')

      act(() => {
        document.documentElement.style.removeProperty('--keyboard')
      })
      await waitFor(() => {
        expect(screen.getByTestId('send-state'), 'the whole form draws it again').not.toHaveAttribute('data-away')
      })
    } finally {
      restore()
    }
  })

  it('is drawn in the short form where no reason stands, and is put away in the low-room state', async () => {
    const restore = standInScreen()
    try {
      const { person } = await open()
      await sendWord(person)
      expect(screen.getByTestId('send-state'), 'the whole form').not.toHaveAttribute('data-away')

      act(() => {
        document.documentElement.style.setProperty('--keyboard', '300px')
      })
      await waitFor(() => {
        expect(sessionElement()).toHaveAttribute('data-keyboard')
      })
      expect(sessionElement(), 'the session has room under the keyboard').not.toHaveAttribute('data-low-room')
      expect(screen.getByTestId('send-state'), 'one line stands above the row: the state line').not.toHaveAttribute('data-away')

      act(() => {
        document.documentElement.style.removeProperty('--keyboard')
      })
      await waitFor(() => {
        expect(sessionElement()).not.toHaveAttribute('data-keyboard')
      })
      putInLowRoom()
      await waitFor(() => {
        expect(sessionElement()).toHaveAttribute('data-low-room')
      })
      await waitFor(() => {
        expect(screen.getByTestId('send-state'), 'the low-room state puts the line away').toHaveAttribute('data-away', '')
      })
      expect(screen.getByTestId('send-state').textContent, 'its words stay in the page').not.toBe('')
    } finally {
      restore()
    }
  })

  it("gives the focus to the composer's line when a sheet closes in the low-room state, where the state line is put away", async () => {
    const restore = standInScreen()
    try {
      const { person } = await open()
      putInLowRoom()
      await waitFor(() => {
        expect(sessionElement()).toHaveAttribute('data-low-room')
      })
      await person.type(screen.getByLabelText('Message this session'), 'ls')
      await person.click(screen.getByRole('button', { name: 'More ways to send' }))
      await person.click(screen.getByRole('button', { name: 'Queue' }))
      // The host takes the queued text, the field empties, and Stop takes Send's place: the control that opened the sheet is gone.
      await waitFor(() => {
        expect(screen.queryByRole('button', { name: 'More ways to send' })).toBeNull()
      })
      const line = await screen.findByTestId('send-state')
      expect(line, 'the low-room state puts the line away').toHaveAttribute('data-away', '')
      const composerLine = document.querySelector('.ms-composer-line')
      expect(composerLine, "the composer's line is drawn").not.toBeNull()
      // The sheet gives the focus back only when its leave has ended. A line that is put away shows no ring: the focus goes to the
      // composer's line, never to the line that is put away.
      await waitFor(
        () => {
          expect(document.activeElement).toBe(composerLine)
        },
        { timeout: LEAVE_MS }
      )
      expect(document.activeElement, 'not the state line that is put away').not.toBe(line)
    } finally {
      restore()
    }
  })
})
