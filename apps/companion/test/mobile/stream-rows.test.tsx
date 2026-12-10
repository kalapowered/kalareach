/**
 * What the rows of the phone's conversation cost and say.
 *
 * The rows are drawn from the host's log under the screen, which draws again for every key typed in the
 * composer. A row is drawn again only where something it shows changed, and its Markdown is read again
 * only where its text did.
 */

import type { ReactNode } from 'react'
import { describe, expect, it, vi } from 'vitest'
import { render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { useLifecycle } from '../../src/mobile/useLifecycle'
import { MobileSession } from '../../src/mobile/views/MobileSession'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** How many times the Markdown renderer has been asked to read a text. */
const reads = vi.hoisted(() => ({ count: 0 }))

vi.mock('../../src/markdown/render', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../src/markdown/render')>()
  return {
    ...actual,
    renderMarkdown: (...given: Parameters<typeof actual.renderMarkdown>) => {
      reads.count += 1
      return actual.renderMarkdown(...given)
    }
  }
})

/** The entries that the history holds: more than the window draws. */
const HISTORY = 450

/** The rows the window draws at most. */
const WINDOW = 400

function Screen(): ReactNode {
  const lifecycle = useLifecycle(null)
  return (
    <MobileSession
      sessionId={SESSION}
      grantId={null}
      surface="ios"
      lifecycle={lifecycle}
      connected={true}
      onBack={() => undefined}
    />
  )
}

describe("the phone's conversation while the person types", () => {
  it('reads no Markdown and draws no row again for a key typed with the window full', async () => {
    const { port, controls } = fakeHost()
    for (let each = 1; each <= HISTORY; each += 1) {
      controls.records.appendEntry(SESSION, 'message', `## Step ${String(each)}\n\nThe **retry timer** waits on a *deadline*.`)
    }
    render(
      <AppProvider port={port}>
        <Screen />
      </AppProvider>
    )
    await screen.findByRole('heading', { name: `Step ${String(HISTORY)}` }, { timeout: 20_000 })
    // 'Show earlier' until the window draws all it can.
    for (let presses = 0; presses < 10; presses += 1) {
      const earlier = screen.queryByRole('button', { name: 'Show earlier' })
      if (earlier === null) break
      await userEvent.click(earlier)
    }
    expect(document.querySelectorAll('.m-stream .m-node'), 'the rows that the window draws').toHaveLength(WINDOW)

    const field = await screen.findByLabelText('Message this session')
    const before = reads.count
    await userEvent.type(field, 'a')
    expect(field).toHaveValue('a')
    expect(reads.count - before, 'texts read for one key typed').toBe(0)
  }, 120_000)
})
