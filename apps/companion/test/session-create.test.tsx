/**
 * Creating a session, and the difference between a managed shell and a stock one.
 *
 * Section 7: a stock shell is an explicit compatibility choice. It keeps creating, attaching,
 * detaching and closing, file transfer, agents and the terminal, and it does not claim the managed
 * empty-prompt Ctrl-D, the launch that installs a command or the reading of the shell's editor.
 * The difference is shown before the session exists and in its status, and a managed shell the
 * host cannot qualify is refused, never replaced with a stock one.
 */

import { describe, expect, it } from 'vitest'
import { act, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

import type { SessionCreateParams } from '@kalareach/protocol'

import { App } from '../src/App'
import { AppProvider, type Place } from '../src/app/state'
import { FakeHostError, fakeHost } from '../src/host/fake'
import type { HostPort } from '../src/host/port'
import { MobileSessions } from './mobile/with-reader'

const ENVIRONMENT = '3f1a2c40-11aa-4b2c-9d3e-000000000001'

function open(port: HostPort, place: Place = { view: 'sessions' }): void {
  render(
    <AppProvider port={port} initialPlace={place}>
      <App />
    </AppProvider>
  )
}

/** Lets everything a settled promise has queued run, the way a macrotask does, without waiting for time. */
async function settled(): Promise<void> {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 0))
  })
}

/** Opens the creation sheet from the session list. */
async function startCreating(person: ReturnType<typeof userEvent.setup>): Promise<HTMLElement> {
  await person.click(await screen.findByRole('button', { name: 'New session' }))
  return screen.findByTestId('sheet')
}

/** What a stock shell's creation from this page asks for, in the directory `cwd`. */
function stockCreation(cwd: string): SessionCreateParams {
  return {
    environment_id: ENVIRONMENT,
    presentation: 'invisible',
    shell: null,
    shell_mode: 'native_compat',
    cwd,
    dimensions: null,
    worker_profile: 'desktop_bound',
    environment_snapshot: [],
    palette: null,
    launch_profile: { startup: 'host_default', fenced_launch: false, command_integrations: [] },
    terminal: null
  }
}

describe('creating a session (KR-REQ-07.21)', () => {
  it('offers a new session only once the connection says it may create one', async () => {
    const { port, controls } = fakeHost()
    open(port)
    expect(await screen.findByRole('button', { name: 'New session' })).toBeInTheDocument()
    act(() => {
      controls.setRights(['session.view', 'terminal.input'])
    })
    await waitFor(() => {
      expect(screen.queryByRole('button', { name: 'New session' })).toBeNull()
    })
  })

  it('shows what a stock shell does not do before the session exists, and creates what was chosen', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    open(port)
    const sheet = await startCreating(person)

    // Both shells, side by side, before anything is created: what differs and what does not.
    const difference = within(sheet).getByTestId('shell-difference')
    expect(difference).toHaveTextContent('Ctrl-D at an empty prompt')
    expect(difference).toHaveTextContent('Detaches this view, and the session keeps running')
    expect(difference).toHaveTextContent('Does what the shell does, and can close the session')
    expect(difference).toHaveTextContent('Start the agent at the prompt for you')
    expect(difference).toHaveTextContent('Show the command for you to type')
    expect(difference).toHaveTextContent('Attaching, detaching and closing')
    const managed = within(sheet).getByRole('radio', { name: /Managed shell/ })
    const stock = within(sheet).getByRole('radio', { name: /Stock shell/ })
    expect(managed).toBeChecked()
    expect(difference).toHaveAttribute('data-chosen', 'managed')

    await person.click(stock)
    expect(difference).toHaveAttribute('data-chosen', 'native_compat')
    // Nothing is created without a directory to start in.
    const create = within(sheet).getByRole('button', { name: 'Create session' })
    expect(create).toBeDisabled()
    await person.type(within(sheet).getByRole('textbox', { name: 'Directory' }), '/Users/rs/work/notes')
    await person.click(create)

    await waitFor(() => {
      expect(controls.sessionCreates).toHaveLength(1)
    })
    expect(controls.sessionCreates[0]).toEqual(stockCreation('/Users/rs/work/notes'))
    // The new session opens, and says in its status that its shell is a stock one.
    const status = await screen.findByTestId('shell-mode')
    expect(status).toHaveTextContent('Stock shell')
    expect(status).toHaveTextContent('Ctrl-D can close this session')
    expect(screen.queryByTestId('sheet')).toBeNull()
  })

  it('creates a managed shell by default, with its launch allowed', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    open(port)
    const sheet = await startCreating(person)
    await person.type(within(sheet).getByRole('textbox', { name: 'Directory' }), '/Users/rs/work/web')
    await person.click(within(sheet).getByRole('button', { name: 'Create session' }))
    await waitFor(() => {
      expect(controls.sessionCreates).toHaveLength(1)
    })
    expect(controls.sessionCreates[0]).toEqual({
      ...stockCreation('/Users/rs/work/web'),
      shell_mode: 'managed',
      launch_profile: { startup: 'host_default', fenced_launch: true, command_integrations: [] }
    })
    // A managed session's status says nothing about a stock shell.
    await screen.findByRole('heading', { name: 'web' })
    expect(screen.queryByTestId('shell-mode')).toBeNull()
  })

  it('starts on the shell the host says it creates by default, and says where that came from', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    controls.withDefaultShell('native_compat', 'host_configuration')
    open(port)
    const sheet = await startCreating(person)

    // The host's choice in its configuration, not the page's own default, is what the sheet starts on.
    expect(within(sheet).getByRole('radio', { name: /Stock shell/ })).toBeChecked()
    expect(within(sheet).getByRole('radio', { name: /Managed shell/ })).not.toBeChecked()
    expect(within(sheet).getByTestId('shell-difference')).toHaveAttribute('data-chosen', 'native_compat')
    const said = within(sheet).getByTestId('shell-default')
    expect(said).toHaveTextContent('This host starts a stock shell unless a session asks for another')
    expect(said).toHaveTextContent('chosen in its configuration')
    expect(said).not.toHaveTextContent('for this session only')

    await person.type(within(sheet).getByRole('textbox', { name: 'Directory' }), '/Users/rs/work/notes')
    await person.click(within(sheet).getByRole('button', { name: 'Create session' }))
    await waitFor(() => {
      expect(controls.sessionCreates).toHaveLength(1)
    })
    expect(controls.sessionCreates[0]).toEqual(stockCreation('/Users/rs/work/notes'))
  })

  it('says the managed shell is the product default when the host’s configuration chose nothing', async () => {
    const person = userEvent.setup()
    const { port } = fakeHost()
    open(port)
    const sheet = await startCreating(person)
    expect(within(sheet).getByRole('radio', { name: /Managed shell/ })).toBeChecked()
    const said = within(sheet).getByTestId('shell-default')
    expect(said).toHaveTextContent('This host starts the managed shell unless a session asks for another')
    expect(said).toHaveTextContent('the product default')
  })

  it('keeps a choice made here to this session, and starts the next opening on the host’s answer again', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    controls.withDefaultShell('native_compat', 'host_configuration')
    open(port)
    let sheet = await startCreating(person)

    // The person asks for the managed shell for this session: the host's default stays what it is,
    // and the sheet says the choice is for this session only.
    await person.click(within(sheet).getByRole('radio', { name: /Managed shell/ }))
    expect(within(sheet).getByTestId('shell-default')).toHaveTextContent(
      'Your choice here is for this session only'
    )
    await person.click(within(sheet).getByRole('button', { name: 'Cancel' }))
    await waitFor(() => {
      expect(screen.queryByTestId('sheet')).toBeNull()
    })

    sheet = await startCreating(person)
    expect(within(sheet).getByRole('radio', { name: /Stock shell/ })).toBeChecked()
    expect(within(sheet).getByTestId('shell-default')).not.toHaveTextContent('for this session only')
    expect(controls.sessionCreates).toHaveLength(0)
  })

  it('does not start a reopened sheet on what the host said at the last opening', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    controls.withDefaultShell('native_compat', 'host_configuration')
    open(port)
    let sheet = await startCreating(person)
    expect(within(sheet).getByRole('radio', { name: /Stock shell/ })).toBeChecked()
    await person.click(within(sheet).getByRole('button', { name: 'Cancel' }))
    await waitFor(() => {
      expect(screen.queryByTestId('sheet')).toBeNull()
    })

    // The host is asked again as the sheet opens, and has not answered yet: nothing it said before
    // is shown as if it were what it says now, and nothing can be created on it.
    const held = controls.hold('hostInfo')
    sheet = await startCreating(person)
    expect(within(sheet).queryByTestId('shell-default')).toBeNull()
    await person.type(within(sheet).getByRole('textbox', { name: 'Directory' }), '/Users/rs/work/notes')
    expect(within(sheet).getByRole('button', { name: 'Create session' })).toBeDisabled()

    held.release()
    expect(await within(sheet).findByTestId('shell-default')).toHaveTextContent('chosen in its configuration')
    expect(within(sheet).getByRole('button', { name: 'Create session' })).toBeEnabled()
  })

  it('says why the host refused a managed shell, and a stock shell is only ever the person’s choice', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    controls.withoutQualifiedShell()
    open(port)
    const sheet = await startCreating(person)
    await person.type(within(sheet).getByRole('textbox', { name: 'Directory' }), '/Users/rs/work/notes')
    await person.click(within(sheet).getByRole('button', { name: 'Create session' }))

    expect(await within(sheet).findByText('This host has no managed shell to start')).toBeInTheDocument()
    expect(sheet).toHaveTextContent(
      'no qualified shell packages are installed; KR_SHELL_PACKAGES names none either'
    )
    expect(controls.sessionCreates).toHaveLength(1)

    // Choosing a stock shell here chooses it and creates nothing; the person creates it.
    await person.click(within(sheet).getByRole('button', { name: 'Choose a stock shell' }))
    expect(within(sheet).getByRole('radio', { name: /Stock shell/ })).toBeChecked()
    expect(controls.sessionCreates).toHaveLength(1)
    await person.click(within(sheet).getByRole('button', { name: 'Create session' }))
    await waitFor(() => {
      expect(controls.sessionCreates).toHaveLength(2)
    })
    expect(controls.sessionCreates[1]?.shell_mode).toBe('native_compat')
  })

  // What is known of a failed request decides what the form offers again: the computer's word and a
  // request that never left give the form back, and an outcome that is unknown, which may have
  // started the session, gives nothing to press again. One code and three values: only the member of
  // the failure changes, the reads that follow complete, and the next press is tried.
  it.each(['refused', 'not_sent', 'unknown'] as const)(
    'sends the next press only where the failure says that no session was started (%s)',
    async (known) => {
      const person = userEvent.setup()
      const { port } = fakeHost()
      let creates = 0
      open({
        ...port,
        sessionCreate: () => {
          creates += 1
          return Promise.reject(new FakeHostError('SESSION_LIMIT', 'No room for another session.', known).toPayload())
        }
      })
      const sheet = await startCreating(person)
      await person.type(within(sheet).getByRole('textbox', { name: 'Directory' }), '/Users/rs/work/notes')
      await person.click(within(sheet).getByRole('button', { name: 'Create session' }))

      if (known === 'unknown') {
        expect(await within(sheet).findByText('Not known whether the session was created')).toBeInTheDocument()
        expect(sheet).toHaveTextContent('The list of sessions shows it if it began.')
        expect(within(sheet).queryByText('The session was not created')).toBeNull()
        expect(sheet).not.toHaveTextContent('No room for another session.')
        expect(within(sheet).getByRole('button', { name: 'Create session' })).toBeDisabled()
      } else {
        expect(await within(sheet).findByText('The session was not created')).toBeInTheDocument()
        expect(sheet).toHaveTextContent('No room for another session.')
        expect(within(sheet).getByRole('button', { name: 'Create session' })).toBeEnabled()
      }
      expect(creates).toBe(1)

      // The reads that follow complete, and the next press is tried: it goes out where nothing was
      // started, and sends nothing where it is not known.
      await settled()
      await person.click(within(sheet).getByRole('button', { name: 'Create session' }))
      await settled()
      expect(creates).toBe(known === 'unknown' ? 1 : 2)
    }
  )

  // The answer form of the same: the host's reply holds only an action's identifier, and it is not a
  // failure. The form says what it says for a failure of which nothing is known, and sends nothing
  // on the next press.
  it('offers nothing to press where the reply to the request holds only an action', async () => {
    const person = userEvent.setup()
    const { port } = fakeHost()
    let creates = 0
    open({
      ...port,
      sessionCreate: () => {
        creates += 1
        return Promise.resolve({ receipt: null, value: null, action_id: 'c2000000-0000-4000-8000-000000000001' })
      }
    })
    const sheet = await startCreating(person)
    await person.type(within(sheet).getByRole('textbox', { name: 'Directory' }), '/Users/rs/work/notes')
    await person.click(within(sheet).getByRole('button', { name: 'Create session' }))

    expect(await within(sheet).findByText('Not known whether the session was created')).toBeInTheDocument()
    expect(sheet).toHaveTextContent('The list of sessions shows it if it began.')
    expect(within(sheet).queryByText('The session was not created')).toBeNull()
    expect(within(sheet).getByRole('button', { name: 'Create session' })).toBeDisabled()
    expect(creates).toBe(1)

    await settled()
    await person.click(within(sheet).getByRole('button', { name: 'Create session' }))
    await settled()
    expect(creates).toBe(1)
  })

  it('labels a stock shell in the session list and in the session’s own settings', async () => {
    const person = userEvent.setup()
    const { port } = fakeHost()
    const created = await port.sessionCreate(stockCreation('/Users/rs/work/notes'), {})
    const sessionId = created.value?.session.session_id ?? ''
    open(port)

    const row = await screen.findByTestId('session-row-4')
    expect(within(row).getByText('Stock shell')).toBeInTheDocument()
    // Its root shell is at a prompt, which is the shell in the foreground rather than an agent.
    expect(within(row).getByText('Terminal')).toBeInTheDocument()
    expect(within(await screen.findByTestId('session-row-1')).queryByText('Stock shell')).toBeNull()

    await person.click(row)
    await person.click(await screen.findByTestId('open-settings'))
    await person.click(await screen.findByRole('button', { name: 'This session' }))
    const shell = await screen.findByTestId('session-shell')
    expect(shell).toHaveTextContent('Stock shell, /bin/zsh')
    expect(shell).toHaveTextContent('Launch buttons show the command for you to type')
    expect(shell).toHaveTextContent('Detach is always there')
    expect(sessionId).not.toBe('')
  })

  it('shows a stock shell’s launch buttons as the command to type, and types nothing', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    const created = await port.sessionCreate(stockCreation('/Users/rs/work/notes'), {})
    open(port, { view: 'session', sessionId: created.value?.session.session_id ?? '', pane: 'semantic' })

    const surface = await screen.findByTestId('launch-instructions')
    expect(surface).toHaveTextContent('nothing is typed into it for you')
    expect(screen.queryByTestId('launch-surface')).toBeNull()
    await person.click(within(surface).getByRole('button', { name: 'Codex CLI' }))
    expect(within(surface).getByTestId('launch-instruction')).toHaveTextContent("Type this at the prompt: 'codex'")
    await person.click(within(surface).getByRole('button', { name: 'Gemini CLI' }))
    expect(within(surface).getByTestId('launch-instruction')).toHaveTextContent("Type this at the prompt: 'gemini'")
    expect(controls.launches).toEqual([])
  })

  // The same command, written for the shell the stock session runs: what a person types at a
  // PowerShell prompt is not what they type at a POSIX one. How a hard word is quoted in each is
  // held by the command-line cases.
  it.each([
    ['zsh', "'codex'"],
    ['fish', "'codex'"],
    ['powershell', "& 'codex'"]
  ] as const)(
    'shows a stock %s session’s command as that shell reads it',
    async (shell, expected) => {
      const person = userEvent.setup()
      const { port } = fakeHost({ stockShell: shell })
      const created = await port.sessionCreate(stockCreation('/Users/rs/work/notes'), {})
      open(port, {
        view: 'session',
        sessionId: created.value?.session.session_id ?? '',
        pane: 'semantic'
      })

      const surface = await screen.findByTestId('launch-instructions')
      await person.click(within(surface).getByRole('button', { name: 'Codex CLI' }))
      expect(within(surface).getByTestId('launch-instruction')).toHaveTextContent(
        `Type this at the prompt: ${expected}`
      )
    }
  )

  it('lists a stock shell as one on the phone', async () => {
    const { port } = fakeHost()
    await port.sessionCreate(stockCreation('/Users/rs/work/notes'), {})
    render(
      <AppProvider port={port}>
        <MobileSessions
          surface="ios"
          onOpen={() => undefined}
          onOpenStarted={() => undefined}
          onOpenComputers={() => undefined}
        />
      </AppProvider>
    )
    const rows = await screen.findAllByRole('button', { name: /Session/ })
    const stock = rows.find((row) => row.textContent?.includes('Session 4'))
    expect(stock).toHaveTextContent('Stock shell')
    expect(rows.find((row) => row.textContent?.includes('Session 1'))).not.toHaveTextContent('Stock shell')
  })
})
