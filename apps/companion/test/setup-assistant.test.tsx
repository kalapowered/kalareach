/**
 * The setup assistant, driven the way a person drives it.
 *
 * The screen under test is the one the desktop shell loads, and the answers come from the scripted
 * host, so what is exercised here is the real path from a protocol record to what somebody is
 * told about their own machine.
 *
 * Two of these are not about a screen at all. One counts every operation the assistant performs
 * from first paint to the last step, because the product's promise is that nothing in setup needs
 * an account and the way to keep that promise is to know exactly what setup calls. The other
 * checks that a capability nobody has established is never shown as one that works.
 */

import { afterEach, describe, expect, it, vi } from 'vitest'
import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

import configuration from '../src-tauri/tauri.conf.json'
import { App } from '../src/App'
import { AppProvider } from '../src/app/state'
import { fakeHost, type FakeHostControls } from '../src/host/fake'
import type { ChosenFile, HeldFile, HostPort } from '../src/host/port'
import { readableBytes } from '../src/setup/host'
import { CHECKS_POLL_MS } from '../src/setup/Setup'

/** Every operation the interface performed, in order. */
function watched(port: HostPort): { port: HostPort; calls: string[] } {
  const calls: string[] = []
  const seen = new Proxy(port, {
    get(target, name: string) {
      const value: unknown = Reflect.get(target, name) as unknown
      if (typeof value !== 'function') return value
      const operation = value as (this: HostPort, ...rest: unknown[]) => unknown
      // Bound to the port, so the operation runs exactly as the interface would have run it.
      return (...args: unknown[]) => {
        calls.push(name)
        return Reflect.apply(operation, target, args)
      }
    }
  })
  return { port: seen, calls }
}

function start(): { controls: FakeHostControls; calls: string[] } {
  const host = fakeHost()
  const { port, calls } = watched(host.port)
  render(
    <AppProvider port={port} initialPlace={{ view: 'setup' }}>
      <App />
    </AppProvider>
  )
  return { controls: host.controls, calls }
}

async function goTo(step: string): Promise<void> {
  await userEvent.click(screen.getByTestId(`setup-step-${step}`))
  await screen.findByTestId(`setup-panel-${step}`)
}

/**
 * A host whose findings can end, as they do when the worker that made them stops: every capability
 * a check had answered is then the platform's own answer again, and the checks are stale.
 */
function startWhereFindingsEnd(): { controls: FakeHostControls; endFindings: () => void } {
  const host = fakeHost()
  let ended = false
  const port = new Proxy(host.port, {
    get(target, name: string) {
      const value: unknown = Reflect.get(target, name) as unknown
      if (name !== 'environmentCapabilities' || typeof value !== 'function') return value
      const read = value as HostPort['environmentCapabilities']
      return async (params: unknown) => {
        const answer = await read.call(target, params)
        if (!ended) return answer
        return {
          ...answer,
          desktop: {
            ...answer.desktop,
            records: answer.desktop.records.map((record) =>
              record.evidence_source === 'disclosed_probe'
                ? {
                    ...record,
                    state: 'not_tested' as const,
                    evidence_source: 'not_probed' as const,
                    disabled_reason:
                      'This host holds no result of the check for it, so nothing establishes it either way. Run the desktop checks'
                  }
                : record
            )
          },
          checks: { ...answer.checks, state: 'stale' as const }
        }
      }
    }
  })
  render(
    <AppProvider port={port} initialPlace={{ view: 'setup' }}>
      <App />
    </AppProvider>
  )
  return {
    controls: host.controls,
    endFindings: () => {
      ended = true
    }
  }
}

/** The line that dates a retained result: the time alone on today's date, the day first on another. */
const CHECKED = /^Checked at (\d{1,2} \w{3} )?\d\d:\d\d$/

describe('the identity setup checks before anything else', () => {
  it('names the application a grant would be filed under, and the host beside it', async () => {
    start()
    const identity = await screen.findByTestId('setup-identity')
    // The scripted host reports the identifier the real application declares, so what the
    // assistant shows here is what a person would see.
    expect(within(identity).getByText(configuration.identifier)).toBeInTheDocument()
    expect(within(identity).getByText('Stable identity')).toBeInTheDocument()
    expect(screen.getByTestId('setup-helper').textContent).toMatch(/kr-controller/)
  })

  it('says outright that a build whose identity moves loses every grant', async () => {
    const { controls } = start()
    await screen.findByTestId('setup-identity')
    controls.setIdentityStable(false)
    await goTo('capabilities')
    await userEvent.click(screen.getByTestId('setup-recheck'))
    await goTo('identity')
    await waitFor(() => {
      expect(screen.getByTestId('setup-identity').textContent).toMatch(
        /Identity moves between launches/
      )
    })
    expect(screen.getByTestId('setup-identity').textContent).toMatch(
      /Install a signed build before granting anything/
    )
    expect(screen.getByTestId('setup-signature').textContent).toMatch(/ad-hoc signature/)
    // The identifier the signature is on is a technical word.
    expect(screen.getByTestId('setup-signature').querySelector('.technical-word')).not.toBeNull()
  })

  it('states what no check can establish, wherever the identity is shown', async () => {
    start()
    const ceiling = await screen.findByTestId('setup-ceiling-identity')
    expect(ceiling.textContent).toMatch(/cannot tell you a permission has been granted/)
    expect(ceiling.textContent).toMatch(/perform the operation the permission guards/)
    // And the signature itself is named, because that is what a grant is filed against.
    expect(screen.getByTestId('setup-signature').textContent).toMatch(/Developer ID Application/)
  })
})

describe('the host\'s worker beside the identity of the application', () => {
  it('names the file the host on this machine starts, and the team that signed it', async () => {
    start()
    const card = await screen.findByTestId('setup-helper')
    expect(within(card).getByTestId('setup-helper-program').textContent).toMatch(/kr-worker$/)
    expect(within(card).getByTestId('setup-helper-signature').textContent).toBe(
      'Developer ID Application: Kala (ABCDE12345)'
    )
    expect(within(card).getByTestId('setup-helper-stable').textContent).toBe('stable')
    // What the reading proves is one file at one moment, and the page says so.
    expect(within(card).getByTestId('setup-ceiling-helper').textContent).toMatch(/next time/)
  })

  it('says a worker is not stable when the identity of the application moves', async () => {
    const { controls } = start()
    await screen.findByTestId('setup-identity')
    controls.setIdentityStable(false)
    await goTo('capabilities')
    await userEvent.click(screen.getByTestId('setup-recheck'))
    await goTo('identity')
    await waitFor(() => {
      expect(screen.getByTestId('setup-helper-stable').textContent).toBe('not stable')
    })
    const card = screen.getByTestId('setup-helper')
    // A comparison that could not be made says so, with its reason below: it does not claim that
    // the worker's grants would be lost, which no check has shown.
    expect(card.textContent).toMatch(/Worker identity could not be confirmed/)
    expect(card.textContent).toMatch(/cannot be compared with it/)
    expect(card.textContent).not.toMatch(/given again/)
  })

  it('states no stability where no grant is filed, and says why nothing was read', async () => {
    const host = fakeHost()
    host.controls.setDesktop('windows')
    render(
      <AppProvider port={host.port} initialPlace={{ view: 'setup' }}>
        <App />
      </AppProvider>
    )
    const card = await screen.findByTestId('setup-helper')
    expect(within(card).getByTestId('setup-helper-program').textContent).toMatch(/kr-worker\.exe$/)
    // No grant is filed under a signature here, so the card states no stability and no signer.
    expect(within(card).queryByTestId('setup-helper-stable')).toBeNull()
    expect(within(card).queryByTestId('setup-helper-signature')).toBeNull()
    expect(card.textContent).not.toMatch(/not stable|given again/)
    // The reason is the platform's: the host's own note, which is all there is to read.
    const note = within(card).getByTestId('setup-helper-note')
    expect(note.textContent).toMatch(/no signing tool/)
    expect(note.textContent).not.toMatch(/own signature/)
    // The explanation of a signature check is not shown beside a note that says none was made.
    expect(within(card).queryByTestId('setup-ceiling-helper')).toBeNull()
  })

  it('reads no worker of a host paired from somewhere else, and says where it is', async () => {
    const { controls } = start()
    await screen.findByTestId('setup-identity')
    controls.reachAsPhone()
    await goTo('capabilities')
    await userEvent.click(screen.getByTestId('setup-recheck'))
    await goTo('identity')
    await waitFor(() => {
      expect(screen.getByTestId('setup-helper-note').textContent).toMatch(/paired from somewhere else/)
    })
    expect(screen.getByTestId('setup-helper-program').textContent).toBe('not named')
    expect(screen.queryByTestId('setup-helper-signature')).toBeNull()
    expect(screen.queryByTestId('setup-helper-stable')).toBeNull()
  })

  it('says so when the host did not report its worker', async () => {
    const host = fakeHost()
    render(
      <AppProvider
        port={{
          ...host.port,
          setupIdentity: async () => {
            const identity = await host.port.setupIdentity()
            return {
              ...identity,
              helper: {
                ...identity.helper,
                status: 'not_reported',
                program: null,
                signature: null,
                stable: false,
                note:
                  'This host did not report its worker, so the file it starts is not named and ' +
                  'its signature was not read.'
              }
            }
          }
        }}
        initialPlace={{ view: 'setup' }}
      >
        <App />
      </AppProvider>
    )
    const note = await screen.findByTestId('setup-helper-note')
    expect(note.textContent).toMatch(/did not report its worker/)
    expect(screen.getByTestId('setup-helper-program').textContent).toBe('not named')
  })
})

describe('the permission categories', () => {
  it('guides each one on its own, with the route the person has to take', async () => {
    start()
    await screen.findByTestId('setup-identity')
    await goTo('permissions')
    for (const pane of ['accessibility', 'screen_recording', 'full_disk_access', 'automation']) {
      const route = screen.getByTestId(`setup-route-${pane}`)
      expect(route.textContent).toMatch(/System Settings/)
      expect(route.textContent).toMatch(/this switch cannot be set from here/)
      expect(screen.getByTestId(`setup-open-${pane}`)).toBeInTheDocument()
    }
  })

  it('says Full Disk Access does not stand in for the others', async () => {
    start()
    await screen.findByTestId('setup-identity')
    await goTo('permissions')
    expect(screen.getByTestId('setup-caveat-full_disk_access').textContent).toMatch(
      /still cannot take a screen image or send a keystroke/
    )
  })

  it('shows the microphone and remote desktop only for the features that use them', async () => {
    start()
    await screen.findByTestId('setup-identity')
    await goTo('permissions')
    expect(screen.getByTestId('setup-permission-microphone').textContent).toMatch(/for voice/)
    expect(screen.getByTestId('setup-permission-remote_desktop').textContent).toMatch(
      /for reaching this desktop from elsewhere/
    )
  })

  it('opens the pane the person asked for and nothing else', async () => {
    const { controls } = start()
    await screen.findByTestId('setup-identity')
    await goTo('permissions')
    await userEvent.click(screen.getByTestId('setup-open-screen_recording'))
    await waitFor(() => {
      expect(controls.openedPanes).toEqual(['screen_recording'])
    })
  })

  it('asks for a restart once a grant was given and the answer did not move', async () => {
    const { controls } = start()
    await screen.findByTestId('setup-identity')
    await goTo('permissions')
    await userEvent.click(screen.getByTestId('setup-open-screen_recording'))
    await waitFor(() => {
      expect(controls.openedPanes.length).toBe(1)
    })
    await goTo('capabilities')
    await userEvent.click(screen.getByTestId('setup-recheck'))
    await waitFor(() => {
      expect(screen.getByTestId('setup-state-desktop.screen_capture').textContent).toBe(
        'Restart required'
      )
    })
    // The visit to the pane did not take the date off the refusal the host still holds.
    expect(screen.getByTestId('setup-capability-desktop.screen_capture').textContent).toMatch(
      /macOS refused it at (\d{1,2} \w{3} )?\d\d:\d\d\. You have been to every settings pane/
    )
  })

  // KR-REQ-11.17: every retained result the page lists says when its check ran, wherever it is
  // listed, so a result that is hours old is never read as one from now.
  it('dates the result beside each capability on a permission card, and dates no answer nothing produced', async () => {
    const { controls } = start()
    await screen.findByTestId('setup-identity')
    controls.grantPermission('desktop.screen_capture')
    await goTo('capabilities')
    await userEvent.click(screen.getByTestId('setup-recheck'))
    await waitFor(() => {
      expect(screen.getByTestId('setup-state-desktop.screen_capture').textContent).toBe('Passed')
    })
    await goTo('permissions')
    const card = screen.getByTestId('setup-permission-screen_recording')
    expect(within(card).getByText('Passed')).toBeInTheDocument()
    expect(within(card).queryByTestId('setup-checked-desktop.screen_capture')?.textContent ?? '').toMatch(CHECKED)
    // A refusal the host holds is dated as well.
    const refused = screen.getByTestId('setup-permission-accessibility')
    expect(within(refused).getByText('Permission required')).toBeInTheDocument()
    expect(within(refused).queryByTestId('setup-checked-desktop.accessibility')?.textContent ?? '').toMatch(CHECKED)
    // A capability the host holds no result for has no time to give.
    expect(screen.queryByTestId('setup-checked-desktop.input_injection')).toBeNull()
  })

  it('dates the result beside each capability on the last step', async () => {
    const { controls } = start()
    await screen.findByTestId('setup-identity')
    controls.grantPermission('desktop.screen_capture')
    await goTo('capabilities')
    await userEvent.click(screen.getByTestId('setup-recheck'))
    await waitFor(() => {
      expect(screen.getByTestId('setup-state-desktop.screen_capture').textContent).toBe('Passed')
    })
    await goTo('ready')
    const summary = screen.getByTestId('setup-summary')
    expect(within(summary).getAllByText('Passed').length).toBeGreaterThan(0)
    expect(within(summary).queryByTestId('setup-checked-desktop.screen_capture')?.textContent ?? '').toMatch(CHECKED)
    expect(within(summary).queryByTestId('setup-checked-desktop.accessibility')?.textContent ?? '').toMatch(CHECKED)
    expect(within(summary).queryByTestId('setup-checked-desktop.input_injection')).toBeNull()
  })

  // KR-REQ-11.17: a check that performed the operation passed at a time, and the page says when.
  it('reports passed, with its time, once the operation itself works', async () => {
    const { controls } = start()
    await screen.findByTestId('setup-identity')
    await goTo('capabilities')
    expect(screen.getByTestId('setup-state-desktop.screen_capture').textContent).toBe(
      'Permission required'
    )
    controls.grantPermission('desktop.screen_capture')
    await userEvent.click(screen.getByTestId('setup-recheck'))
    await waitFor(() => {
      expect(screen.getByTestId('setup-state-desktop.screen_capture').textContent).toBe('Passed')
    })
    expect(
      screen.getByTestId('setup-capability-desktop.screen_capture').textContent
    ).toMatch(/did the thing and it worked at (\d{1,2} \w{3} )?\d\d:\d\d\./)
  })
})

describe('what the machine can do, and how that is known', () => {
  it('keeps a tool-specific permission its own record rather than a global success', async () => {
    const { controls } = start()
    await screen.findByTestId('setup-identity')
    await goTo('capabilities')
    controls.grantPermission('desktop.accessibility')
    await userEvent.click(screen.getByTestId('setup-recheck'))
    await waitFor(() => {
      expect(screen.getByTestId('setup-state-desktop.accessibility').textContent).toBe('Passed')
    })
    expect(screen.getByTestId('setup-state-desktop.screen_capture').textContent).toBe(
      'Permission required'
    )
    expect(screen.getByTestId('setup-state-desktop.input_injection').textContent).toBe('Not checked')
  })

  it('shows a check nobody has run as a first-class answer rather than a failure', async () => {
    start()
    await screen.findByTestId('setup-identity')
    await goTo('capabilities')
    const card = screen.getByTestId('setup-capability-desktop.input_injection')
    expect(within(card).getByText('Not checked')).toBeInTheDocument()
    expect(card.textContent).toMatch(/nothing is known about it either way/i)
    expect(card.textContent).not.toMatch(/failed|broken|error/i)
  })

  // KR-REQ-11.17: a check that passed and whose findings then ended is a capability the host holds
  // no result for. The page says that, and never that nothing has done the thing, which a check did.
  it('says the host holds no result once the findings of a passed check ended, not that nothing was done', async () => {
    const { controls, endFindings } = startWhereFindingsEnd()
    await screen.findByTestId('setup-identity')
    controls.grantPermission('desktop.screen_capture')
    await goTo('capabilities')
    await userEvent.click(screen.getByTestId('setup-recheck'))
    await waitFor(() => {
      expect(screen.getByTestId('setup-state-desktop.screen_capture').textContent).toBe('Passed')
    })
    endFindings()
    await userEvent.click(screen.getByTestId('setup-recheck'))
    await waitFor(() => {
      expect(screen.getByTestId('setup-state-desktop.screen_capture').textContent).toBe(
        'Not checked'
      )
    })
    await goTo('ready')
    const summary = screen.getByTestId('setup-summary')
    expect(summary.textContent).toMatch(/holds no result of a check for it/)
    expect(summary.textContent).toMatch(/the one it held has ended/)
    expect(summary.textContent).not.toMatch(/nothing has done/i)
  })

  it('says what produced each answer and what would make it stale', async () => {
    start()
    await screen.findByTestId('setup-identity')
    await goTo('capabilities')
    await userEvent.click(screen.getByTestId('setup-evidence-toggle-desktop.screen_capture'))
    const card = screen.getByTestId('setup-capability-desktop.screen_capture')
    expect(card.textContent).toMatch(/a check run in this execution context/)
    expect(card.textContent).toMatch(/\/usr\/sbin\/screencapture/)
    expect(card.textContent).toMatch(/desktop_bound/)
    expect(card.textContent).toMatch(/the tool is replaced/)
    expect(card.textContent).toMatch(/a permission changes/)
    expect(card.textContent).toMatch(/you log in again/)
  })

  it('says the read of a nominated file is about that file, not about an installed program', async () => {
    start()
    await screen.findByTestId('setup-identity')
    await goTo('capabilities')
    await userEvent.click(screen.getByTestId('setup-evidence-toggle-desktop.authorised_file_read'))
    const card = screen.getByTestId('setup-capability-desktop.authorised_file_read')
    expect(card.textContent).toMatch(/the one file it was given/)
    expect(card.textContent).not.toMatch(/nothing installed/)
  })

  it('names no file for a read that no file was nominated for', async () => {
    const { controls } = start()
    await screen.findByTestId('setup-identity')
    controls.setFileNominated(false)
    await goTo('capabilities')
    await userEvent.click(screen.getByTestId('setup-recheck'))
    // The setup page nominates none, so this is the record a person normally reads. Its reason
    // says that no file was nominated; a row that said what it was about would name a file nobody
    // gave.
    await waitFor(() => {
      expect(screen.getByTestId('setup-reason-desktop.authorised_file_read').textContent).toMatch(
        /no file was nominated/
      )
    })
    await userEvent.click(screen.getByTestId('setup-evidence-toggle-desktop.authorised_file_read'))
    const card = screen.getByTestId('setup-capability-desktop.authorised_file_read')
    expect(within(card).getByText('Established by')).toBeInTheDocument()
    expect(within(card).queryByText('About')).toBeNull()
    expect(card.textContent).not.toMatch(/the one file it was given/)
    expect(card.textContent).not.toMatch(/nothing installed/)
  })

  it('declares what each check does before any of them is asked for', async () => {
    const { controls } = start()
    await screen.findByTestId('setup-identity')
    await goTo('capabilities')
    await userEvent.click(screen.getByTestId('setup-run-checks'))
    const effects = await screen.findByTestId('setup-effects')
    expect(effects.textContent).toMatch(/removes it before answering/)
    expect(effects.textContent).toMatch(/Selects nothing, moves nothing, clicks nothing/)
    expect(effects.textContent).toMatch(/only inside a test context of its own/)
    expect(screen.getByTestId('sheet').textContent).toMatch(
      /None of them sends input to an application you did not ask about/
    )
    expect(screen.getByTestId('sheet').textContent).toMatch(/macOS may ask you to allow something/)
    // Being shown the list asked for nothing, and neither does leaving it.
    expect(controls.checkRuns).toEqual([])
    await userEvent.click(screen.getByTestId('setup-checks-not-now'))
    expect(controls.checkRuns).toEqual([])
  })

  it('never says the count is complete while something is unchecked', async () => {
    start()
    await screen.findByTestId('setup-identity')
    const tally = await screen.findByTestId('setup-tally')
    await waitFor(() => {
      expect(tally.textContent).toMatch(/3 of 6 ready or passed/)
    })
    expect(tally.textContent).toMatch(/2 waiting on you/)
    expect(tally.textContent).toMatch(/1 not checked/)
  })

  // KR-REQ-11.17: a check that ran and established nothing is a dated result, so the rail does not
  // count it under "not checked", which is for a capability the host holds no result for.
  it('does not count a dated result that established nothing as not checked', async () => {
    const { controls } = start()
    await screen.findByTestId('setup-identity')
    controls.setFileNominated(false)
    await goTo('capabilities')
    await userEvent.click(screen.getByTestId('setup-recheck'))
    await waitFor(() => {
      expect(screen.getByTestId('setup-state-desktop.authorised_file_read').textContent).toBe(
        'Not established'
      )
    })
    await goTo('ready')
    const summary = screen.getByTestId('setup-summary')
    expect(
      within(summary).getByTestId('setup-checked-desktop.authorised_file_read').textContent
    ).toMatch(/^Checked at /)
    for (const line of [screen.getByTestId('setup-tally'), summary]) {
      expect(line.textContent).toMatch(/1 not checked/)
      expect(line.textContent).not.toMatch(/2 not checked/)
    }
  })
})

describe('how KalaReach runs here', () => {
  it('offers the graphical host, the headless host, a shell startup entry and a terminal profile separately', async () => {
    start()
    await screen.findByTestId('setup-identity')
    await goTo('host')
    for (const id of ['gui_host', 'headless_host', 'shell_startup', 'terminal_profile']) {
      const card = screen.getByTestId(`setup-install-${id}`)
      expect(within(card).getByRole('switch')).toHaveAttribute('aria-checked', 'false')
    }
  })

  it('says what a logout does to each profile', async () => {
    start()
    await screen.findByTestId('setup-identity')
    await goTo('host')
    expect(screen.getByTestId('setup-persistence-gui_host').textContent).toMatch(
      /Ends when you log out/
    )
    expect(screen.getByTestId('setup-persistence-headless_host').textContent).toMatch(
      /not established here/
    )
  })

  // KR-REQ-03.27: setup offers the mains-only setting and never turns it on, battery use is a
  // choice of its own, and the assistant has no switch that sets either.
  it('offers the sleep setting and leaves it off', async () => {
    start()
    await screen.findByTestId('setup-identity')
    await goTo('host')
    const sleep = screen.getByTestId('setup-sleep')
    expect(screen.getByTestId('setup-sleep-now').textContent).toMatch(/It is off\./)
    expect(screen.getByTestId('setup-sleep-off').textContent).toMatch(/set now/)
    expect(sleep.textContent).toMatch(/Setting up KalaReach does not change it/)
    expect(screen.getByTestId('setup-sleep-mains_only').textContent).toMatch(
      /kr host power --set mains_only/
    )
    expect(screen.getByTestId('setup-sleep-battery_too').textContent).toMatch(
      /separate choice from the one above/
    )
    expect(within(sleep).queryByRole('switch')).toBeNull()
  })

  it('states the download size from the host before anything is fetched', async () => {
    const { controls } = start()
    await screen.findByTestId('setup-identity')
    await goTo('host')
    // The size is the host's own figure for the file it would fetch, not a number this screen holds.
    expect((await screen.findByTestId('setup-model-size')).textContent).toBe(
      `${readableBytes(1_561_318_368)} to download, from huggingface.co.`
    )
    expect(controls.descriptionDownloads).toEqual([])
  })

  it('finishes with descriptions not downloaded and nothing installed', async () => {
    start()
    await screen.findByTestId('setup-identity')
    await goTo('host')
    await screen.findByTestId('setup-model-size')
    await goTo('ready')
    expect(screen.getByTestId('setup-nothing-chosen').textContent).toMatch(
      /KalaReach works from here without any of it/
    )
    expect(screen.getByTestId('setup-chosen-descriptions').textContent).toMatch(/Not downloaded/)
  })
})

describe('what setup costs a person', () => {
  it('asks for no account and says so', async () => {
    start()
    await screen.findByTestId('setup-identity')
    await goTo('ready')
    const said = screen.getByTestId('setup-panel-ready').textContent ?? ''
    expect(said).toMatch(/no Cloudflare, Stripe, Firebase or Apple developer account/)
    expect(said).toMatch(/nothing on this screen signed you up for anything/)
  })

  // KR-REQ-26.42: setup needs no Cloudflare, Stripe, Firebase or Apple account: from first paint to
  // the last step it performs only the setup host operations, and none of them signs in, pairs, pays
  // or registers for anything.
  it('performs only these host operations from first paint to the last step', async () => {
    const { calls } = start()
    await screen.findByTestId('setup-identity')
    for (const step of ['permissions', 'capabilities', 'host', 'ready']) {
      await goTo(step)
    }
    await userEvent.click(screen.getByTestId('setup-step-capabilities'))
    await screen.findByTestId('setup-panel-capabilities')
    await userEvent.click(screen.getByTestId('setup-recheck'))
    await waitFor(() => {
      expect(screen.getByTestId('setup-recheck').textContent).toBe('Read again')
    })

    // The shell's own connection watch, event subscription and watch for owner confirmations are
    // the application's, not setup's, and so are its read of the account the sidebar names, of the
    // drafts and channel messages kept on this device and of the colour mode the window is in, which
    // reach no host.
    const own = calls.filter(
      (name) =>
        ![
          'deviceDrafts',
          'deviceChannelMessages',
          'connectionState',
          'watchConnection',
          'onConnection',
          'subscribe',
          'accountStatus',
          'onAccount',
          'ownerConfirmations',
          'onConfirmations',
          'settingsView',
          'onSettings'
        ].includes(name)
    )
    // Setup reads the host's checks and descriptions, this application's identity, and which file
    // this application holds for the read check and when that changes, which reach no host either.
    expect(new Set(own)).toEqual(
      new Set([
        'setupIdentity',
        'environmentCapabilities',
        'descriptionSetup',
        'heldAuthorisedFile',
        'onAuthorisedFileChanged'
      ])
    )
    // Nothing on this path signs in, pairs, pays or registers for anything. The shell's read of
    // where the account stands, and its subscription to changes, sign nothing in.
    for (const name of calls.filter((name) => !['accountStatus', 'onAccount'].includes(name))) {
      expect(name).not.toMatch(/account|sign|billing|stripe|firebase|apple/i)
    }
  })

  it('opens a settings pane only when the person presses the control for it', async () => {
    const { calls, controls } = start()
    await screen.findByTestId('setup-identity')
    await goTo('permissions')
    expect(calls).not.toContain('openSettingsPane')
    expect(controls.openedPanes).toEqual([])
    await userEvent.click(screen.getByTestId('setup-open-accessibility'))
    await waitFor(() => {
      expect(controls.openedPanes).toEqual(['accessibility'])
    })
  })
})

describe('the checks, asked for from the sheet that lists them', () => {
  afterEach(() => {
    vi.useRealTimers()
  })

  async function nothingRunYet(): Promise<{ controls: FakeHostControls; calls: string[] }> {
    const started = start()
    await screen.findByTestId('setup-identity')
    started.controls.setChecks({
      state: 'not_run',
      started_at_ms: null,
      finished_at_ms: null,
      session_id: null
    })
    await goTo('capabilities')
    await userEvent.click(screen.getByTestId('setup-recheck'))
    await waitFor(() => {
      expect(screen.getByTestId('setup-checks-state').dataset.state).toBe('not_run')
    })
    return started
  }

  // KR-REQ-11.17: a host that holds no run has also started again since one, so the line says the
  // host holds no result, which is true of both, and not that the checks were never run.
  it('says the host holds no result of the checks, not that they have not been run', async () => {
    await nothingRunYet()
    const line = screen.getByTestId('setup-checks-state')
    expect(line.textContent).toBe(
      'This host holds no result of the checks, so the answers below are what the system says.'
    )
    expect(line.textContent).not.toMatch(/have not been run/)
  })

  it('asks the host only from the button on the sheet, naming the environment and no file', async () => {
    const { controls, calls } = await nothingRunYet()
    await userEvent.click(screen.getByTestId('setup-run-checks'))
    await screen.findByTestId('setup-effects')
    expect(calls).not.toContain('environmentCapabilitiesCheck')
    await userEvent.click(screen.getByTestId('setup-checks-run'))
    await waitFor(() => {
      expect(controls.checkRuns).toHaveLength(1)
    })
    expect(Object.keys(controls.checkRuns[0] ?? {})).toEqual(['environment_id'])
    // The card behind the sheet says they are running, and the control that asks is not offered
    // again until they have ended.
    await waitFor(() => {
      expect(screen.getByTestId('setup-checks-state').dataset.state).toBe('running')
    })
    expect(screen.getByTestId('setup-checks-state').textContent).toMatch(
      /macOS may ask you to allow something/
    )
    // The control on the card stays where the focus came back to; the run is not offered twice
    // because the button on the list that starts it is not.
    expect(screen.getByTestId('setup-run-checks')).toBeEnabled()
    await userEvent.click(screen.getByTestId('setup-run-checks'))
    expect(await screen.findByTestId('setup-checks-run')).toBeDisabled()
    expect(screen.getByTestId('setup-checks-run').textContent).toBe('Running…')
    expect(controls.checkRuns).toHaveLength(1)
  })

  it('offers the list of effects on the permissions step to be read and not to be run from', async () => {
    const { controls } = start()
    await screen.findByTestId('setup-identity')
    await goTo('permissions')
    await userEvent.click(screen.getByTestId('setup-explain-checks'))
    await screen.findByTestId('setup-effects')
    expect(screen.queryByTestId('setup-checks-run')).toBeNull()
    expect(controls.checkRuns).toEqual([])
  })

  it('goes on asking where the run stands when the read after the start fails', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    const { controls } = await nothingRunYet()
    await userEvent.click(screen.getByTestId('setup-run-checks'))
    // The host takes the request, and the next reading of this machine does not arrive.
    controls.failNextCapabilities('the host did not answer')
    await userEvent.click(await screen.findByTestId('setup-checks-run'))
    await waitFor(() => {
      expect(controls.checkRuns).toHaveLength(1)
    })
    await waitFor(() => {
      expect(screen.getByTestId('setup-checks-state').dataset.state).toBe('running')
    })
    // So the page still knows a run is going, and finds out when it ends.
    controls.setChecks({ state: 'current', finished_at_ms: '1700000060000' })
    await vi.advanceTimersByTimeAsync(CHECKS_POLL_MS)
    await waitFor(() => {
      expect(screen.getByTestId('setup-checks-state').dataset.state).toBe('current')
    })
  })

  it('goes on asking where the run stands when the connection is lost after the host took the request', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    const host = fakeHost()
    // The host takes the request and the connection goes before anything is read again. A reading
    // that finds no host leaves the page without records, and the run goes on all the same.
    const port: HostPort = {
      ...host.port,
      environmentCapabilitiesCheck: async (params) => {
        const settled = await host.port.environmentCapabilitiesCheck(params)
        host.controls.setConnected(false)
        return settled
      }
    }
    render(
      <AppProvider port={port} initialPlace={{ view: 'setup' }}>
        <App />
      </AppProvider>
    )
    await screen.findByTestId('setup-identity')
    host.controls.setChecks({
      state: 'not_run',
      started_at_ms: null,
      finished_at_ms: null,
      session_id: null
    })
    await goTo('capabilities')
    await userEvent.click(screen.getByTestId('setup-recheck'))
    await waitFor(() => {
      expect(screen.getByTestId('setup-checks-state').dataset.state).toBe('not_run')
    })
    await userEvent.click(screen.getByTestId('setup-run-checks'))
    await userEvent.click(await screen.findByTestId('setup-checks-run'))
    await waitFor(() => {
      expect(host.controls.checkRuns).toHaveLength(1)
    })
    await screen.findByText('No host is answering on this machine')
    // The host is back, and the run ended while the page could not hear.
    host.controls.setConnected(true)
    host.controls.setChecks({ state: 'current', finished_at_ms: '1700000060000' })
    await vi.advanceTimersByTimeAsync(CHECKS_POLL_MS * 2)
    await waitFor(() => {
      expect(screen.getByTestId('setup-checks-state').dataset.state).toBe('current')
    })
    expect(host.controls.checkRuns).toHaveLength(1)
  })

  it('goes on asking where a run stands that another window started, when the connection is lost', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    const { controls } = await nothingRunYet()
    // The host is running the checks for somebody else, and this page reads that.
    controls.setChecks({ state: 'running', started_at_ms: '1700000000000', finished_at_ms: null })
    await userEvent.click(screen.getByTestId('setup-recheck'))
    await waitFor(() => {
      expect(screen.getByTestId('setup-checks-state').dataset.state).toBe('running')
    })
    // The connection goes while the person reads again, so the reading finds no host.
    controls.setConnected(false)
    await userEvent.click(screen.getByTestId('setup-recheck'))
    await screen.findByText('No host is answering on this machine')
    // It comes back, and the run ended meanwhile.
    controls.setConnected(true)
    controls.setChecks({ state: 'current', finished_at_ms: '1700000060000' })
    await vi.advanceTimersByTimeAsync(CHECKS_POLL_MS * 2)
    await waitFor(() => {
      expect(screen.getByTestId('setup-checks-state').dataset.state).toBe('current')
    })
    expect(controls.checkRuns).toEqual([])
  })

  it('stops saying no host answers once a later poll is answered', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    const { controls } = await nothingRunYet()
    await userEvent.click(screen.getByTestId('setup-run-checks'))
    await userEvent.click(await screen.findByTestId('setup-checks-run'))
    await waitFor(() => {
      expect(screen.getByTestId('setup-checks-state').dataset.state).toBe('running')
    })
    // One poll is not answered; the next is.
    controls.failNextCapabilities('the host did not answer')
    await vi.advanceTimersByTimeAsync(CHECKS_POLL_MS)
    await screen.findByText(/the host did not answer/i)
    await vi.advanceTimersByTimeAsync(CHECKS_POLL_MS)
    await waitFor(() => {
      expect(screen.queryByText(/the host did not answer/i)).toBeNull()
    })
    expect(screen.getByTestId('setup-checks-state').dataset.state).toBe('running')
  })

  it('does not read the identity again, or count a reading, while it asks where a run stands', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    const { controls, calls } = await nothingRunYet()
    await userEvent.click(screen.getByTestId('setup-run-checks'))
    await userEvent.click(await screen.findByTestId('setup-checks-run'))
    await waitFor(() => {
      expect(screen.getByTestId('setup-checks-state').dataset.state).toBe('running')
    })
    const identityReads = calls.filter((name) => name === 'setupIdentity').length
    await vi.advanceTimersByTimeAsync(CHECKS_POLL_MS * 3)
    expect(calls.filter((name) => name === 'setupIdentity')).toHaveLength(identityReads)
    expect(controls.checkRuns).toHaveLength(1)
  })

  it('asks the host where a run stands while it runs, and stops once it has ended', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    const { controls } = await nothingRunYet()
    await userEvent.click(screen.getByTestId('setup-run-checks'))
    await userEvent.click(await screen.findByTestId('setup-checks-run'))
    await waitFor(() => {
      expect(screen.getByTestId('setup-checks-state').dataset.state).toBe('running')
    })
    controls.setChecks({ state: 'current', finished_at_ms: '1700000060000' })
    await vi.advanceTimersByTimeAsync(CHECKS_POLL_MS)
    await waitFor(() => {
      expect(screen.getByTestId('setup-checks-state').dataset.state).toBe('current')
    })
    expect(controls.checkRuns).toHaveLength(1)
  })

  it('says why nothing ran, and that the checks need running again once something changed', async () => {
    const { controls } = await nothingRunYet()
    controls.setChecks({ state: 'failed', failure: 'no_session' })
    await userEvent.click(screen.getByTestId('setup-recheck'))
    const failed = await screen.findByText('The checks did not run')
    expect(failed.parentElement?.textContent).toMatch(/start a session and run them again/)
    controls.setChecks({ state: 'stale', failure: null, finished_at_ms: '1700000060000' })
    await userEvent.click(screen.getByTestId('setup-recheck'))
    const stale = await screen.findByText('The checks need running again')
    expect(stale.parentElement?.textContent).toMatch(/a login, a session, an update or a tool/)
    // KR-REQ-11.17: the banner says when the checks last ran, so the answers below are not read
    // as current.
    expect(stale.parentElement?.textContent).toMatch(
      /They last ran at (\d{1,2} \w{3} )?\d\d:\d\d\. Something they ran against changed/
    )
  })
})

describe('when there is no host on this machine', () => {
  it('still says what this Mac will be asked for, in whole sentences', async () => {
    const host = fakeHost()
    host.controls.setConnected(false)
    const { port } = watched(host.port)
    render(
      <AppProvider port={port} initialPlace={{ view: 'setup' }}>
        <App />
      </AppProvider>
    )
    await screen.findByTestId('setup-identity')
    await goTo('permissions')
    const banner = await screen.findByText('No host is answering on this machine')
    const said = banner.parentElement?.textContent ?? ''
    expect(said).toMatch(/This host cannot be contacted right now\. The steps below/)
    // The categories are still guided, because they are facts about this Mac rather than about
    // a host that happens to be running.
    expect(screen.getByTestId('setup-permission-accessibility')).toBeInTheDocument()
  })
})

describe('what a restart is asked for, and what a record is about', () => {
  it('waits for every grant that stands behind a capability before it asks for a restart', async () => {
    const { controls } = start()
    await screen.findByTestId('setup-identity')
    await goTo('permissions')
    // Reading the accessibility tree is behind two grants. One of them is not enough.
    await userEvent.click(screen.getByTestId('setup-open-accessibility'))
    await waitFor(() => {
      expect(controls.openedPanes).toEqual(['accessibility'])
    })
    await goTo('capabilities')
    await userEvent.click(screen.getByTestId('setup-recheck'))
    await waitFor(() => {
      expect(screen.getByTestId('setup-recheck').textContent).toBe('Read again')
    })
    expect(screen.getByTestId('setup-state-desktop.accessibility').textContent).toBe(
      'Permission required'
    )

    // Both of them, and the answer becomes the one that tells the person what to do next.
    await goTo('permissions')
    await userEvent.click(screen.getByTestId('setup-open-automation'))
    await waitFor(() => {
      expect(controls.openedPanes).toEqual(['accessibility', 'automation'])
    })
    await goTo('capabilities')
    await userEvent.click(screen.getByTestId('setup-recheck'))
    await waitFor(() => {
      expect(screen.getByTestId('setup-state-desktop.accessibility').textContent).toBe(
        'Restart required'
      )
    })
    // The screen capture is behind a grant nobody was sent to, so it stays what it was.
    expect(screen.getByTestId('setup-state-desktop.screen_capture').textContent).toBe(
      'Permission required'
    )
  })

  it('names what each answer was established about, so one file is not read as a grant', async () => {
    start()
    await screen.findByTestId('setup-identity')
    await goTo('permissions')
    // An answer from a program is about that program. The file a person nominated is not one: the
    // host's record of its read names no path, so nothing on this page does either.
    expect(screen.getByTestId('setup-about-desktop.screen_capture').textContent).toMatch(
      /\/usr\/sbin\/screencapture/
    )
    expect(screen.queryByTestId('setup-about-desktop.authorised_file_read')).toBeNull()
    expect(screen.getByTestId('setup-caveat-full_disk_access').textContent).toMatch(
      /a file outside the places macOS protects establishes nothing/
    )
    expect(screen.getByTestId('setup-caveat-full_disk_access').textContent).not.toMatch(/named beside/)
  })

  it('says it installs nothing itself, and names the command where there is one', async () => {
    start()
    await screen.findByTestId('setup-identity')
    await goTo('host')
    expect(screen.getByTestId('setup-panel-host').textContent).toMatch(
      /Nothing on this screen installs anything/
    )
    // An offer with a command of its own names it, and each names its own; the others do not
    // invent one.
    expect(screen.getByTestId('setup-install-shell_startup').textContent).toMatch(
      /kr shell install/
    )
    expect(screen.getByTestId('setup-install-terminal_profile').textContent).toMatch(
      /kr host terminal-profile install <terminal>/
    )
    expect(screen.getByTestId('setup-install-terminal_profile').textContent).not.toMatch(
      /kr shell install/
    )
    // A window of the profile that can make no session is the person's own shell, after one line;
    // it no longer waits for a key.
    expect(screen.getByTestId('setup-install-terminal_profile').textContent).toMatch(
      /the window will be your own shell/
    )
    expect(screen.getByTestId('setup-install-terminal_profile').textContent).not.toMatch(
      /press a key/
    )
    // The profile becomes the application's default, and the default it had comes back when the
    // profile is removed: the text no longer says the default is left alone.
    expect(screen.getByTestId('setup-install-terminal_profile').textContent).toMatch(
      /make it the default/
    )
    expect(screen.getByTestId('setup-install-terminal_profile').textContent).toMatch(
      /removing the profile puts it back/
    )
    expect(screen.getByTestId('setup-install-terminal_profile').textContent).not.toMatch(
      /the default profile/
    )
    expect(screen.getByTestId('setup-install-gui_host').textContent).not.toMatch(/kr host install/)
    await userEvent.click(within(screen.getByTestId('setup-install-gui_host')).getByRole('switch'))
    await goTo('ready')
    const commands = screen.getByTestId('setup-commands')
    expect(commands.textContent).toMatch(/Nothing on this screen installed anything/)
    expect(commands.textContent).toMatch(/The graphical host/)
  })

  it('keeps the shell startup entry and the terminal profile apart, each with its own command', async () => {
    start()
    await screen.findByTestId('setup-identity')
    await goTo('host')
    await userEvent.click(
      within(screen.getByTestId('setup-install-terminal_profile')).getByRole('switch')
    )
    expect(
      within(screen.getByTestId('setup-install-shell_startup')).getByRole('switch')
    ).toHaveAttribute('aria-checked', 'false')
    await goTo('ready')
    let commands = screen.getByTestId('setup-commands')
    expect(commands.textContent).toMatch(/kr host terminal-profile install <terminal>/)
    expect(commands.textContent).not.toMatch(/kr shell install/)

    await goTo('host')
    await userEvent.click(
      within(screen.getByTestId('setup-install-terminal_profile')).getByRole('switch')
    )
    await userEvent.click(
      within(screen.getByTestId('setup-install-shell_startup')).getByRole('switch')
    )
    await goTo('ready')
    commands = screen.getByTestId('setup-commands')
    expect(commands.textContent).toMatch(/kr shell install/)
    expect(commands.textContent).not.toMatch(/kr host terminal-profile/)
  })

  it('shows a fetch the host was asked for on its own, with nothing else chosen', async () => {
    const { controls } = start()
    await screen.findByTestId('setup-identity')
    await goTo('host')
    await userEvent.click(await screen.findByTestId('setup-model-download'))
    await waitFor(() => {
      expect(controls.descriptionDownloads).toEqual([{ action: 'start' }])
    })
    await screen.findByTestId('setup-model-progress')
    await goTo('ready')
    expect(screen.queryByTestId('setup-nothing-chosen')).toBeNull()
    expect(screen.getByTestId('setup-chosen-descriptions').textContent).toMatch(/Downloading/)
    expect(screen.getByTestId('setup-descriptions-asked').textContent).toMatch(/you asked it to/)
  })

  // The host was fetching when it stopped answering, so the fetch may still run: the summary says
  // so, in the card's words, and counts it as asked for.
  it('shows a fetch that may still run on the ready step while the host does not answer', async () => {
    const { controls } = start()
    await screen.findByTestId('setup-identity')
    await goTo('host')
    await userEvent.click(await screen.findByTestId('setup-model-download'))
    await screen.findByTestId('setup-model-progress')
    act(() => {
      controls.setConnected(false)
    })
    await waitFor(
      () => {
        expect(screen.queryByTestId('setup-model-lost')).not.toBeNull()
      },
      { timeout: 3000 }
    )
    await goTo('ready')
    expect(screen.queryByTestId('setup-nothing-chosen')).toBeNull()
    expect(screen.getByTestId('setup-chosen-descriptions').textContent).toMatch(
      /Downloading, not confirmed/
    )
    expect(screen.getByTestId('setup-descriptions-asked').textContent).toMatch(/you asked it to/)
    expect(screen.getByTestId('setup-descriptions-asked').textContent).toMatch(
      /the fetch may still run/
    )
  })
})

describe('what the page says of the file the read check reads, while the application is asked', () => {
  /** A read of the held file that stays out until the case answers it, and every read so far. */
  function reads(): {
    held: HostPort['heldAuthorisedFile']
    out: {
      answer: (file: ChosenFile | null, dialogOpen?: boolean) => void
      fail: (message: string) => void
    }[]
  } {
    const out: {
      answer: (file: ChosenFile | null, dialogOpen?: boolean) => void
      fail: (message: string) => void
    }[] = []
    return {
      out,
      held: () =>
        new Promise<HeldFile>((resolve, reject) => {
          out.push({
            answer: (file, dialogOpen = false) => {
              resolve({ dialog_open: dialogOpen, file })
            },
            fail: (message) => {
              reject(new Error(message))
            }
          })
        })
    }
  }

  /** The application's word that what it holds changed, given when the case says so. */
  function changes(): {
    onAuthorisedFileChanged: HostPort['onAuthorisedFileChanged']
    tell: () => void
  } {
    const listeners = new Set<() => void>()
    return {
      onAuthorisedFileChanged: (listener) => {
        listeners.add(listener)
        return Promise.resolve(() => {
          listeners.delete(listener)
        })
      },
      tell: () => {
        for (const listener of listeners) listener()
      }
    }
  }

  /** The sheet that runs the checks, open on a host that has run none, `answering` in place of the host's own. */
  async function sheetWith(answering: Partial<HostPort>): Promise<FakeHostControls> {
    const host = fakeHost()
    const port: HostPort = { ...host.port, ...answering }
    render(
      <AppProvider port={port} initialPlace={{ view: 'setup' }}>
        <App />
      </AppProvider>
    )
    await screen.findByTestId('setup-identity')
    host.controls.setChecks({
      state: 'not_run',
      started_at_ms: null,
      finished_at_ms: null,
      session_id: null
    })
    await openTheSheet()
    return host.controls
  }

  /** Opens the sheet that runs the checks, from the screen of setup as it first opens. */
  async function openTheSheet(): Promise<void> {
    await goTo('capabilities')
    await userEvent.click(screen.getByTestId('setup-recheck'))
    await waitFor(() => {
      expect(screen.getByTestId('setup-checks-state').dataset.state).toBe('not_run')
    })
    await userEvent.click(screen.getByTestId('setup-run-checks'))
    await screen.findByTestId('setup-effects')
  }

  const NONE = 'No file chosen. The read check will read nothing and say so.'
  const NOTES = 'File chosen: notes.txt. The next run reads it once.'
  const line = (): HTMLElement => screen.getByTestId('setup-checks-file')

  it('says nothing of the file, and allows no run, while the application has not answered', async () => {
    const { held, out } = reads()
    const controls = await sheetWith({ heldAuthorisedFile: held })
    await waitFor(() => {
      expect(out.length).toBeGreaterThan(0)
    })
    // The first read is out: nothing is known, so nothing is said and no run is allowed.
    expect(line().textContent).toBe('')
    expect(screen.getByTestId('setup-checks-run')).toBeDisabled()
    out.at(-1)?.answer(null)
    await waitFor(() => {
      expect(line().textContent).toBe(NONE)
    })
    expect(screen.getByTestId('setup-checks-run')).toBeEnabled()

    // A file is chosen, and the page reads again: the earlier answer, none, does not stand while
    // the application is asked, when the application may already hold the file.
    controls.answerFileDialog('notes.txt')
    const before = out.length
    await userEvent.click(screen.getByTestId('setup-checks-choose'))
    await waitFor(() => {
      expect(out.length).toBeGreaterThan(before)
    })
    expect(line().textContent).toBe('')
    expect(screen.getByTestId('setup-checks-run')).toBeDisabled()
    out.at(-1)?.answer({ name: 'notes.txt' })
    await waitFor(() => {
      expect(line().textContent).toBe(NOTES)
    })
    expect(screen.getByTestId('setup-checks-run')).toBeEnabled()
  })

  it('does not know the file after a read that fails, and allows no run until a read answers', async () => {
    const { held, out } = reads()
    const controls = await sheetWith({ heldAuthorisedFile: held })
    await waitFor(() => {
      expect(out.length).toBeGreaterThan(0)
    })
    out.at(-1)?.answer({ name: 'notes.txt' })
    await waitFor(() => {
      expect(line().textContent).toBe(NOTES)
    })

    // The application is asked again and does not answer: the earlier name is not the page's to
    // say, and the run that would read it is not offered.
    controls.answerFileDialog(null)
    const before = out.length
    await userEvent.click(screen.getByTestId('setup-checks-choose'))
    await waitFor(() => {
      expect(out.length).toBeGreaterThan(before)
    })
    out.at(-1)?.fail('the application did not answer')
    await screen.findByText(/the application did not answer/)
    expect(line().textContent).toBe('')
    expect(screen.getByTestId('setup-checks-run')).toBeDisabled()

    // A read that answers is the one the page believes.
    const again = out.length
    await userEvent.click(screen.getByTestId('setup-checks-choose'))
    await waitFor(() => {
      expect(out.length).toBeGreaterThan(again)
    })
    out.at(-1)?.answer(null)
    await waitFor(() => {
      expect(line().textContent).toBe(NONE)
    })
    expect(screen.getByTestId('setup-checks-run')).toBeEnabled()
  })

  it('drops an answer that is older than the newest read', async () => {
    const { held, out } = reads()
    const controls = await sheetWith({ heldAuthorisedFile: held })
    await waitFor(() => {
      expect(out.length).toBeGreaterThan(0)
    })
    out.at(-1)?.answer(null)
    await waitFor(() => {
      expect(line().textContent).toBe(NONE)
    })

    // Two reads are out at once: a dialog that closed, and then another.
    controls.answerFileDialog('notes.txt')
    const first = out.length
    await userEvent.click(screen.getByTestId('setup-checks-choose'))
    await waitFor(() => {
      expect(out.length).toBeGreaterThan(first)
    })
    const older = out.at(-1)
    const second = out.length
    await userEvent.click(screen.getByTestId('setup-checks-choose'))
    await waitFor(() => {
      expect(out.length).toBeGreaterThan(second)
    })
    const newest = out.at(-1)

    // The newest answers, and the older answer, which the application gave before the file was
    // held, comes after it and is not believed.
    newest?.answer({ name: 'notes.txt' })
    await waitFor(() => {
      expect(line().textContent).toBe(NOTES)
    })
    await act(async () => {
      older?.answer(null)
      await Promise.resolve()
    })
    expect(line().textContent).toBe(NOTES)
    expect(screen.getByTestId('setup-checks-run')).toBeEnabled()
  })

  it('says nothing of the file, and allows no run, while the application says its dialog is open, and asks again when it is told that what it holds changed', async () => {
    const { held, out } = reads()
    const heard = changes()
    await sheetWith({
      heldAuthorisedFile: held,
      onAuthorisedFileChanged: heard.onAuthorisedFileChanged
    })
    await waitFor(() => {
      expect(out.length).toBeGreaterThan(0)
    })
    out.at(-1)?.answer({ name: 'notes.txt' })
    await waitFor(() => {
      expect(line().textContent).toBe(NOTES)
    })
    expect(screen.getByTestId('setup-checks-run')).toBeEnabled()

    // The platform's dialog opens where the window does not wait for it, so the screen was left and
    // opened again, or another screen opened it. The file held may be replaced by its answer.
    const opened = out.length
    act(() => {
      heard.tell()
    })
    await waitFor(() => {
      expect(out.length).toBeGreaterThan(opened)
    })
    out.at(-1)?.answer({ name: 'notes.txt' }, true)
    await act(async () => {
      await Promise.resolve()
    })
    expect(line().textContent).toBe('')
    expect(screen.getByTestId('setup-checks-run')).toBeDisabled()

    // The dialog closes with a choice, and the page is told.
    const closed = out.length
    act(() => {
      heard.tell()
    })
    await waitFor(() => {
      expect(out.length).toBeGreaterThan(closed)
    })
    out.at(-1)?.answer({ name: 'chosen.txt' })
    await waitFor(() => {
      expect(line().textContent).toBe('File chosen: chosen.txt. The next run reads it once.')
    })
    expect(screen.getByTestId('setup-checks-run')).toBeEnabled()
  })

  it('says nothing of the file, and allows no run, in a screen opened again while the platform dialog is open', async () => {
    // The window does not wait for the dialog on every platform, so a person can leave the screen
    // that asked and open it again while the dialog is still open.
    let dialogOpen = false
    let held: ChosenFile | null = null
    let answer: (file: ChosenFile | null) => void = () => undefined
    const heard = changes()
    await sheetWith({
      chooseAuthorisedFile: () =>
        new Promise<ChosenFile | null>((resolve) => {
          dialogOpen = true
          answer = (file) => {
            dialogOpen = false
            if (file !== null) held = file
            resolve(file)
          }
        }),
      heldAuthorisedFile: () => Promise.resolve({ dialog_open: dialogOpen, file: held }),
      onAuthorisedFileChanged: heard.onAuthorisedFileChanged
    })
    await waitFor(() => {
      expect(line().textContent).toBe(NONE)
    })
    await userEvent.click(screen.getByTestId('setup-checks-choose'))

    await userEvent.click(screen.getByRole('button', { name: 'Pair with a host' }))
    await userEvent.click(screen.getByRole('button', { name: 'Set up this Mac' }))
    await screen.findByTestId('setup-identity')
    await openTheSheet()
    // The new screen reads while the dialog is open: it is not told that none is chosen.
    expect(line().textContent).toBe('')
    expect(screen.getByTestId('setup-checks-run')).toBeDisabled()

    // The dialog answers, the application tells every screen, and the new screen says the file.
    await act(async () => {
      answer({ name: 'chosen.txt' })
      heard.tell()
      await Promise.resolve()
    })
    await waitFor(() => {
      expect(line().textContent).toBe('File chosen: chosen.txt. The next run reads it once.')
    })
    expect(screen.getByTestId('setup-checks-run')).toBeEnabled()
  })

  it('registers to be told that what the application holds changed before it reads, so that no change falls between', async () => {
    const { held, out } = reads()
    let registered: () => void = () => undefined
    await sheetWith({
      heldAuthorisedFile: held,
      onAuthorisedFileChanged: () =>
        new Promise<() => void>((resolve) => {
          registered = () => {
            resolve(() => undefined)
          }
        })
    })
    // Nothing is asked of the application while the page cannot yet hear it change.
    await act(async () => {
      await Promise.resolve()
    })
    expect(out.length).toBe(0)
    expect(line().textContent).toBe('')
    expect(screen.getByTestId('setup-checks-run')).toBeDisabled()
    act(() => {
      registered()
    })
    await waitFor(() => {
      expect(out.length).toBeGreaterThan(0)
    })
    out.at(-1)?.answer(null)
    await waitFor(() => {
      expect(line().textContent).toBe(NONE)
    })
  })

  it('says why it cannot know the file when it cannot be told of a change, and allows no run', async () => {
    const { held, out } = reads()
    await sheetWith({
      heldAuthorisedFile: held,
      onAuthorisedFileChanged: () => Promise.reject(new Error('the application cannot be heard'))
    })
    await screen.findByText(/the application cannot be heard/)
    expect(out.length).toBe(0)
    expect(line().textContent).toBe('')
    expect(screen.getByTestId('setup-checks-run')).toBeDisabled()
  })

  it('allows no run after a dialog answers while the page cannot be told of a change', async () => {
    // A registration that failed, and one that has not answered: the page cannot know that what it
    // reads stays what the application holds, so no answer it reads, a dialog's included, is believed.
    for (const registering of [
      () => Promise.reject(new Error('the application cannot be heard')),
      () => new Promise<() => void>(() => undefined)
    ]) {
      const { held, out } = reads()
      const controls = await sheetWith({
        heldAuthorisedFile: held,
        onAuthorisedFileChanged: registering
      })
      controls.answerFileDialog('notes.txt')
      await userEvent.click(screen.getByTestId('setup-checks-choose'))
      await waitFor(() => {
        expect(out.length).toBeGreaterThan(0)
      })
      out.at(-1)?.answer({ name: 'notes.txt' })
      await act(async () => {
        await Promise.resolve()
      })
      expect(line().textContent).toBe('')
      expect(screen.getByTestId('setup-checks-run')).toBeDisabled()
      cleanup()
    }
  })

  it('allows no run while the platform dialog is open', async () => {
    let close: (file: ChosenFile | null) => void = () => undefined
    await sheetWith({
      chooseAuthorisedFile: () =>
        new Promise<ChosenFile | null>((resolve) => {
          close = resolve
        })
    })
    await waitFor(() => {
      expect(line().textContent).toBe(NONE)
    })
    expect(screen.getByTestId('setup-checks-run')).toBeEnabled()
    await userEvent.click(screen.getByTestId('setup-checks-choose'))
    // The dialog answers nothing yet: a file may be held by the time it does.
    expect(screen.getByTestId('setup-checks-run')).toBeDisabled()
    await act(async () => {
      close(null)
      await Promise.resolve()
    })
    await waitFor(() => {
      expect(screen.getByTestId('setup-checks-run')).toBeEnabled()
    })
  })
})
