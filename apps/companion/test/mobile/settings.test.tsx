/**
 * The phone's settings, opened from every screen (KR-REQ-13.09).
 *
 * Settings are not a destination: a person changing how the application looks has not left what
 * they were doing. They open over the screen as a sheet, a session stays behind them with its
 * draft, and closing them, by any route, is back where the person was and nowhere else.
 */

import { describe, expect, it } from 'vitest'
import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

import { AppProvider } from '../../src/app/state'
import { BackStackProvider } from '../../src/components/back-stack'
import { fakeHost, type FakeHostControls } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
import type { MobilePlatform } from '../../src/mobile/platform'
import { openRow } from './open-row'

const SURFACES: readonly MobilePlatform[] = ['ios', 'android']

/** Presses the platform's Back, as the host delivers it to the page on Android. */
function pressBack(controls: FakeHostControls): void {
  act(() => {
    controls.pressBack()
  })
}

/** A pointer event at a height, with the time it happened, so a gesture means the same on every machine. */
function gesture(type: string, clientY: number, timeStamp: number): PointerEvent {
  const event = new PointerEvent(type, { bubbles: true, clientY })
  Object.defineProperty(event, 'timeStamp', { value: timeStamp })
  return event
}

/** The shell on `surface`, with a person ready to drive it. */
function start(surface: MobilePlatform) {
  const { port, controls } = fakeHost()
  const person = userEvent.setup()
  render(
    <AppProvider port={port}>
      <BackStackProvider source={port}>
        <MobileApp surface={surface} storage={null} />
      </BackStackProvider>
    </AppProvider>
  )
  return { person, controls }
}

/** Opens the first session, as a person does from the list. */
async function inSession(person: ReturnType<typeof userEvent.setup>): Promise<void> {
  await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
  await openRow(person)
  await screen.findByLabelText('Message this session')
}

describe('settings without leaving a live session', () => {
  it('opens settings from inside a session, and the session stays open behind them', async () => {
    const person = userEvent.setup()
    const { port } = fakeHost()
    render(
      <AppProvider port={port}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
    await screen.findByLabelText('Message this session')
    await person.click(await screen.findByRole('button', { name: /Settings/ }, { timeout: 2000 }))
    expect(screen.getByLabelText('Message this session')).toBeInTheDocument()
  })

  for (const surface of SURFACES) {
    it(`offers the appearance and Advanced, closed, over the session, on ${surface}`, async () => {
      const { person } = start(surface)
      await inSession(person)
      const field = screen.getByLabelText<HTMLTextAreaElement>('Message this session')
      await person.type(field, 'a draft the sheet must not take')
      await person.click(screen.getByRole('button', { name: 'Settings' }))
      const sheet = await screen.findByRole('dialog', { name: 'Settings' })
      expect(within(sheet).getByRole('button', { name: 'Advanced' })).toHaveAttribute('aria-expanded', 'false')
      expect(within(sheet).queryByRole('button', { name: 'Sync service' })).toBeNull()
      const chooser = within(sheet).getByRole('group', { name: 'Appearance' })
      expect(within(chooser).getAllByRole('radio').map((radio) => radio.parentElement?.textContent)).toEqual([
        'Light',
        'Dark',
        'System'
      ])
      // Behind the sheet the session is as it was, with what was typed.
      expect(field).toBeInTheDocument()
      expect(field.value).toBe('a draft the sheet must not take')
      // The bar names the session as the list named it that the person opened it from.
      expect(screen.getByRole('heading', { level: 1 })).toHaveTextContent('kalareach')
    })
  }

  it('applies the appearance a person chooses, and keeps the session', async () => {
    const { person } = start('android')
    await inSession(person)
    await person.click(screen.getByRole('button', { name: 'Settings' }))
    const sheet = await screen.findByRole('dialog', { name: 'Settings' })
    await person.click(within(sheet).getByRole('radio', { name: 'Dark' }))
    expect(document.documentElement.dataset.preference).toBe('dark')
    expect(screen.getByLabelText('Message this session')).toBeInTheDocument()
    await person.click(within(sheet).getByRole('radio', { name: 'System' }))
  })

  it('closes with its own button, Escape or the scrim, each back in the same session', async () => {
    for (const surface of SURFACES) {
      for (const route of ['button', 'escape', 'scrim'] as const) {
        const where = `${route} on ${surface}`
        const { person, controls } = start(surface)
        await inSession(person)
        await person.click(screen.getByRole('button', { name: 'Settings' }))
        const sheet = await screen.findByRole('dialog', { name: 'Settings' })
        await waitFor(() => {
          expect(sheet).toHaveAttribute('data-presentation', 'here')
        })
        if (route === 'button') await person.click(within(sheet).getByRole('button', { name: 'Close settings' }))
        else if (route === 'escape') await person.keyboard('{Escape}')
        else await person.click(screen.getByTestId('sheet-scrim'))
        await waitFor(() => {
          expect(screen.queryByRole('dialog', { name: 'Settings' })).toBeNull()
        })
        expect(screen.getByLabelText('Message this session'), where).toBeInTheDocument()
        expect(screen.getByRole('heading', { level: 1 }), where).toHaveTextContent('kalareach')
        // Only Android has a system Back: its next press leaves the session, as it always did.
        if (surface === 'android') {
          pressBack(controls)
          await waitFor(() => {
            expect(screen.queryByLabelText('Message this session'), where).toBeNull()
          })
          expect(controls.appLeft.count, where).toBe(0)
        }
        cleanup()
      }
    }
  })

  it('takes the system back to close the settings first, and leaves the session only on the next', async () => {
    const { person, controls } = start('android')
    await inSession(person)
    await person.click(screen.getByRole('button', { name: 'Settings' }))
    await screen.findByRole('dialog', { name: 'Settings' })
    pressBack(controls)
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Settings' })).toBeNull()
    })
    expect(screen.getByLabelText('Message this session')).toBeInTheDocument()
    expect(controls.appLeft.count).toBe(0)
    pressBack(controls)
    await waitFor(() => {
      expect(screen.queryByLabelText('Message this session')).toBeNull()
    })
    expect(screen.getByRole('heading', { level: 1 })).toHaveTextContent('Sessions')
    // From the list no surface is left: the next Back leaves the application, once.
    expect(controls.appLeft.count).toBe(0)
    pressBack(controls)
    expect(controls.appLeft.count).toBe(1)
  })

  it('returns from a page inside the settings to the settings first, and closes the sheet on the next', async () => {
    const { person, controls } = start('android')
    await inSession(person)
    await person.click(screen.getByRole('button', { name: 'Settings' }))
    const sheet = await screen.findByRole('dialog', { name: 'Settings' })
    await person.click(within(sheet).getByRole('button', { name: 'Advanced' }))
    await person.click(await within(sheet).findByRole('button', { name: 'Sync service' }))
    await within(sheet).findByTestId('settings-back')

    pressBack(controls)
    await waitFor(() => {
      expect(within(sheet).queryByTestId('settings-back')).toBeNull()
    })
    expect(screen.getByRole('dialog', { name: 'Settings' })).toBeInTheDocument()
    expect(controls.appLeft.count).toBe(0)

    pressBack(controls)
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Settings' })).toBeNull()
    })
    expect(screen.getByLabelText('Message this session')).toBeInTheDocument()
  })

  it('goes from the account over a session to the session, then the list, then leaves', async () => {
    const { person, controls } = start('android')
    await inSession(person)
    await person.click(screen.getByRole('button', { name: 'Settings' }))
    const sheet = await screen.findByRole('dialog', { name: 'Settings' })
    // The settings close and the account page opens in one change: one Back is left for each place.
    await person.click(within(sheet).getByTestId('settings-account'))
    await screen.findByTestId('mobile-account')
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Settings' })).toBeNull()
    })

    pressBack(controls)
    await screen.findByLabelText('Message this session')
    pressBack(controls)
    await waitFor(() => {
      expect(screen.queryByLabelText('Message this session')).toBeNull()
    })
    expect(screen.getByRole('heading', { level: 1 })).toHaveTextContent('Sessions')
    expect(controls.appLeft.count).toBe(0)
    pressBack(controls)
    expect(controls.appLeft.count).toBe(1)
  })

  it('closes the session over which the account was opened on a second Back that follows at once, and leaves nothing', async () => {
    const { person, controls } = start('android')
    await inSession(person)
    await person.click(screen.getByRole('button', { name: 'Settings' }))
    const sheet = await screen.findByRole('dialog', { name: 'Settings' })
    await person.click(within(sheet).getByTestId('settings-account'))
    await screen.findByTestId('mobile-account')
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Settings' })).toBeNull()
    })

    // Two Backs with no wait between them: the first goes to the session, the second closes it.
    act(() => {
      controls.pressBack()
      controls.pressBack()
    })
    await waitFor(() => {
      expect(screen.queryByLabelText('Message this session')).toBeNull()
    })
    expect(screen.getByRole('heading', { level: 1 })).toHaveTextContent('Sessions')
    expect(controls.appLeft.count).toBe(0)
    pressBack(controls)
    expect(controls.appLeft.count).toBe(1)
  })

  it('keeps Tab inside the sheet whichever appearance is chosen', async () => {
    const { person } = start('ios')
    await inSession(person)
    await person.click(screen.getByRole('button', { name: 'Settings' }))
    const sheet = await screen.findByRole('dialog', { name: 'Settings' })
    for (const choice of ['Dark', 'Light', 'System']) {
      // A group of radios is one stop for Tab, at the checked one. Tab round the whole sheet, forwards
      // and back: focus never leaves it, and comes back to the radio that is checked.
      await person.click(within(sheet).getByRole('radio', { name: choice }))
      for (let step = 0; step < 14; step += 1) {
        await person.tab()
        expect(sheet.contains(document.activeElement), `${choice} forwards, step ${String(step)}`).toBe(true)
      }
      for (let step = 0; step < 14; step += 1) {
        await person.tab({ shift: true })
        expect(sheet.contains(document.activeElement), `${choice} back, step ${String(step)}`).toBe(true)
      }
      await person.click(within(sheet).getByRole('radio', { name: choice }))
      await person.tab()
      await person.tab({ shift: true })
      expect(within(sheet).getByRole('radio', { name: choice }), choice).toHaveFocus()
    }
  })

  it('carries a sheet that closes under a held grip the rest of the way out, however the hold ends', async () => {
    for (const end of ['pointerup', 'pointercancel'] as const) {
      const { person, controls } = start('android')
      await inSession(person)
      await person.click(screen.getByRole('button', { name: 'Settings' }))
      const sheet = await screen.findByRole('dialog', { name: 'Settings' })
      await waitFor(() => {
        expect(sheet).toHaveAttribute('data-presentation', 'here')
      })
      const grip = screen.getByTestId('sheet-grip')
      act(() => {
        grip.dispatchEvent(gesture('pointerdown', 200, 1_000))
      })
      // The system's back closes the sheet while a finger holds it.
      pressBack(controls)
      await waitFor(() => {
        expect(sheet).toHaveAttribute('data-open', 'false')
      })
      act(() => {
        grip.dispatchEvent(gesture(end, 200, 1_300))
      })
      await waitFor(() => {
        expect(screen.queryByTestId('sheet'), end).toBeNull()
      })
      expect(screen.getByLabelText('Message this session'), end).toBeInTheDocument()
      cleanup()
    }
  })

  it('puts the settings control on every place, and three places on the bar', async () => {
    for (const surface of SURFACES) {
      const { person } = start(surface)
      for (const destination of [/^Needs you/, /^Sessions/, /^Computers/]) {
        // The inbox has a view of its own named "Needs you", so a place is found on the bar.
        const bar = within(await screen.findByRole('navigation', { name: 'Sections' }))
        await person.click(await bar.findByRole('button', { name: destination }))
        await person.click(screen.getByRole('button', { name: 'Settings' }))
        const sheet = await screen.findByRole('dialog', { name: 'Settings' })
        await person.click(within(sheet).getByRole('button', { name: 'Close settings' }))
        await waitFor(() => {
          expect(screen.queryByRole('dialog', { name: 'Settings' }), `${surface} ${String(destination)}`).toBeNull()
        })
      }
      expect(
        Array.from(screen.getByRole('navigation', { name: 'Sections' }).querySelectorAll('.m-tab-label')).map(
          (label) => label.textContent
        )
      ).toEqual(['Needs you', 'Sessions', 'Computers'])
      cleanup()
    }
  })

  it('closes on the system back from a place that holds no session, and stays on that place', async () => {
    const { person, controls } = start('android')
    await person.click(await screen.findByRole('button', { name: /^Computers/ }))
    await person.click(screen.getByRole('button', { name: 'Settings' }))
    await screen.findByRole('dialog', { name: 'Settings' })
    pressBack(controls)
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Settings' })).toBeNull()
    })
    // The place's own pairing entry has a heading of its own, so the bar's is found by its name.
    expect(screen.getByRole('heading', { level: 1, name: 'Computers' })).toBeInTheDocument()
    expect(controls.appLeft.count).toBe(0)
  })
})
