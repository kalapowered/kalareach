import { act, render, waitFor } from '@testing-library/react'
import { describe, expect, it } from 'vitest'

import { App } from '../src/App'
import { AppProvider, type Place } from '../src/app/state'
import { fakeHost } from '../src/host/fake'
import type { HostLabel } from '../src/host/port'

/** What the connection indicator in the top bar says. */
function indicator(container: HTMLElement): string | null | undefined {
  return container.querySelector('.topbar .connection')?.textContent
}

/** A place that reads nothing about the connection itself, so every connection read is the shell's. */
const NEUTRAL: Place = { view: 'changesets' }

const UNREACHABLE = 'this host cannot be contacted right now'

/** The application over a scripted host, in the state the test sets before the page is drawn. */
function shell() {
  const { port, controls } = fakeHost()
  const view = () =>
    render(
      <AppProvider port={port} initialPlace={NEUTRAL}>
        <App />
      </AppProvider>
    )
  return { controls, view }
}

/** A paired host as native code names it: `reference` is what the page names it by, `name` what people call it. */
function paired(name: string, reference = 'studio-reference'): HostLabel {
  return { kind: 'paired', reference, name }
}

describe('the words of a live connection in the top bar', () => {
  it('names the host on this computer as this machine', async () => {
    const { controls, view } = shell()
    controls.setHostInUse({ kind: 'local' })
    const { container } = view()
    await waitFor(() => {
      expect(indicator(container)).toBe('Connected to this machine')
    })
  })

  it('names a paired host by what people call it and not as this machine', async () => {
    const { controls, view } = shell()
    controls.reachAsPairedDevice()
    const { container } = view()
    await waitFor(() => {
      expect(indicator(container)).toBe('Connected to Studio')
    })
    expect(indicator(container)).not.toContain('this machine')
  })

  it('names the host by its name and never by the reference the page keeps for it', async () => {
    const { controls, view } = shell()
    controls.reachAsPairedDevice()
    controls.setHostInUse(paired('Build lab', 'ref-7f3a91c2'))
    const { container } = view()
    await waitFor(() => {
      expect(indicator(container)).toBe('Connected to Build lab')
    })
    expect(indicator(container)).not.toContain('ref-7f3a91c2')
  })

  // Native code names a host that gave it no name "your host"; a name that is present and blank is the
  // same state, so the page says the same word.
  it('says your host when the name is empty or only blanks', async () => {
    const { controls, view } = shell()
    controls.reachAsPairedDevice()
    controls.setHostInUse(paired(''))
    const { container } = view()
    await waitFor(() => {
      expect(indicator(container)).toBe('Connected to your host')
    })
    act(() => {
      controls.setHostInUse(paired('   '))
    })
    expect(indicator(container)).toBe('Connected to your host')
  })

  it('shows a name without the blanks around it', async () => {
    const { controls, view } = shell()
    controls.reachAsPairedDevice()
    controls.setHostInUse(paired('  Studio  '))
    const { container } = view()
    await waitFor(() => {
      expect(indicator(container)).toBe('Connected to Studio')
    })
  })

  // A name is another machine's text inside a sentence about which machine a person is connected to.
  it('does not let a name that turns the words round read as this machine', async () => {
    const { controls, view } = shell()
    controls.reachAsPairedDevice()
    // The override character makes what follows it read right to left: "enihcam siht" reads "this machine".
    controls.setHostInUse(paired('‮enihcam siht'))
    const { container } = view()
    await waitFor(() => {
      expect(indicator(container)).toBe('Connected to ‹U+202E›enihcam siht')
    })
    expect(indicator(container)).not.toContain('‮')
  })

  it('shows the marks of a name made only of invisible characters and does not take it for blank', async () => {
    const { controls, view } = shell()
    controls.reachAsPairedDevice()
    controls.setHostInUse(paired('​'))
    const { container } = view()
    await waitFor(() => {
      expect(indicator(container)).toBe('Connected to ‹U+200B›')
    })
    act(() => {
      controls.setHostInUse(paired('  ⁠​  '))
    })
    expect(indicator(container)).toBe('Connected to ‹U+2060›‹U+200B›')
  })

  // The two cases below hold what the page's rule for a name leaves alone: it marks only the
  // characters that hide or reorder text, so combining marks and the letters of a right-to-left
  // script stay as written.
  it('leaves a name with combining marks as it is', async () => {
    const { controls, view } = shell()
    controls.reachAsPairedDevice()
    controls.setHostInUse(paired('Café build lab, Zoë'))
    const { container } = view()
    await waitFor(() => {
      expect(indicator(container)).toBe('Connected to Café build lab, Zoë')
    })
  })

  it('leaves a name in a right-to-left script as it is', async () => {
    const { controls, view } = shell()
    controls.reachAsPairedDevice()
    controls.setHostInUse(paired('מחשב הבנייה'))
    const { container } = view()
    await waitFor(() => {
      expect(indicator(container)).toBe('Connected to מחשב הבנייה')
    })
    act(() => {
      controls.setHostInUse(paired('خادم البناء'))
    })
    expect(indicator(container)).toBe('Connected to خادم البناء')
  })

  it('keeps the state first and the whole of a long name in the node that a reader reads', async () => {
    const LONG =
      'The shared build machine in the second floor lab, rack four, left side, behind the printers ' +
      'and the old plotter that nobody has switched on since the move, next to the spare screens'
    const UNBROKEN = `studio-${'x'.repeat(120)}`
    const { controls, view } = shell()
    controls.reachAsPairedDevice()
    controls.setHostInUse(paired(LONG))
    const { container } = view()
    await waitFor(() => {
      expect(indicator(container)).toBe(`Connected to ${LONG}`)
    })
    const words = container.querySelector('.topbar .connection .status-words')
    expect(words?.textContent).toBe(`Connected to ${LONG}`)
    expect(words?.textContent?.startsWith('Connected to ')).toBe(true)
    // The dot is out of what a reader reads: the words carry the state.
    expect(container.querySelector('.topbar .connection .status-dot')?.getAttribute('aria-hidden')).toBe(
      'true'
    )
    act(() => {
      controls.setHostInUse(paired(UNBROKEN))
    })
    expect(container.querySelector('.topbar .connection .status-words')?.textContent).toBe(
      `Connected to ${UNBROKEN}`
    )
  })

  it("reads an organisation's host as any paired host", async () => {
    const { controls, view } = shell()
    controls.reachAsPhone({ organisation: true })
    const { container } = view()
    await waitFor(() => {
      expect(indicator(container)).toBe('Connected to Studio')
    })
  })

  it('follows the host in use as it changes, with the page open', async () => {
    const { controls, view } = shell()
    const { container } = view()
    await waitFor(() => {
      expect(indicator(container)).toBe('Connected to this machine')
    })
    act(() => {
      controls.reachAsPairedDevice()
    })
    expect(indicator(container)).toBe('Connected to Studio')
    act(() => {
      controls.setHostInUse(paired('Studio two', 'second-reference'))
    })
    expect(indicator(container)).toBe('Connected to Studio two')
    act(() => {
      controls.reachAsOwner()
      controls.setHostInUse({ kind: 'local' })
    })
    expect(indicator(container)).toBe('Connected to this machine')
  })

  // `paired` is the fact about the live connection; the host in use only gives the name. The native
  // side never reports a live connection together with a host in use that disagrees with it (a host
  // switch ends the connection first), so this case and the next are defensive: only the scripted
  // host makes these states.
  it('says your host for a connection to a paired host that names no host', async () => {
    const { controls, view } = shell()
    controls.reachAsPairedDevice()
    controls.setHostInUse(null)
    const { container } = view()
    await waitFor(() => {
      expect(indicator(container)).toBe('Connected to your host')
    })
    act(() => {
      controls.setHostInUse({ kind: 'local' })
    })
    expect(indicator(container)).toBe('Connected to your host')
  })

  // Defensive, as the case above: the native side does not report a paired host in use with a
  // connection that is not to a paired host.
  it('says this machine for a connection that is not to a paired host, whatever host is in use', async () => {
    const { controls, view } = shell()
    controls.setHostInUse(paired('Studio'))
    const { container } = view()
    await waitFor(() => {
      expect(indicator(container)).toBe('Connected to this machine')
    })
    act(() => {
      controls.setHostInUse(null)
    })
    expect(indicator(container)).toBe('Connected to this machine')
  })

  it('keeps the reason words when there is no connection, whatever the host is', async () => {
    const { controls, view } = shell()
    controls.reachAsPairedDevice()
    controls.setConnected(false)
    const { container } = view()
    await waitFor(() => {
      expect(indicator(container)).toBe(UNREACHABLE)
    })
    act(() => {
      controls.setHostInUse(paired(''))
    })
    expect(indicator(container)).toBe(UNREACHABLE)
    act(() => {
      controls.setHostInUse({ kind: 'local' })
    })
    expect(indicator(container)).toBe(UNREACHABLE)
    act(() => {
      controls.setHostInUse(null)
    })
    expect(indicator(container)).toBe(UNREACHABLE)
  })
})
