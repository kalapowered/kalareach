/**
 * The companion's third-party notice: the file the desktop installers carry and the text the interface
 * opens in the account panel.
 */

import { afterEach, describe, expect, it, vi } from 'vitest'
import { render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

import { Notices } from '../src/components/Notices'
import {
  NOTICES_FAILED,
  NOTICES_HIDE,
  NOTICES_READING,
  NOTICES_SHOW,
  NOTICES_TITLE
} from '../src/model/notices'
import committed from '../../../docs/releases/companion-third-party-notices.txt?raw'
import licence from '../../../LICENSE?raw'
import linux from '../src-tauri/tauri.linux.conf.json'
import macos from '../src-tauri/tauri.macos.conf.json'
import shared from '../src-tauri/tauri.conf.json'
import windows from '../src-tauri/tauri.windows.conf.json'

// Where the desktop configurations point, from the folder of the Tauri project.
const NOTICE_SOURCE = '../../../docs/releases/companion-third-party-notices.txt'

afterEach(() => {
  vi.unstubAllGlobals()
})

describe('the notice the desktop installers carry', () => {
  it('maps the committed text under its own file name in each desktop bundle', () => {
    const configurations = { macos, linux, windows }
    for (const [platform, configuration] of Object.entries(configurations)) {
      expect(configuration.bundle.resources, platform).toEqual({
        [NOTICE_SOURCE]: 'companion-third-party-notices.txt'
      })
    }
    expect(committed).toContain('THIRD-PARTY NOTICES')
  })

  it('names every mapped resource by the file name of its source', () => {
    // The WiX bundler of the Tauri command line keeps the directory part of a resource's target and
    // names the file after its source, so an installed MSI and an administrative extract of it hold
    // the source's file name whatever the target says. The NSIS installer keeps the whole target. A
    // target that differs from its source in the file name would be placed differently by the two.
    const lastComponent = (path: string): string => path.split('/').pop() ?? ''
    const configurations = { macos, linux, windows }
    const renamed: string[] = []
    for (const [platform, configuration] of Object.entries(configurations)) {
      const mapped = Object.entries(configuration.bundle.resources)
      expect(mapped.length, platform).toBeGreaterThan(0)
      for (const [source, target] of mapped) {
        if (lastComponent(target) !== lastComponent(source)) renamed.push(`${platform}: ${source} -> ${target}`)
      }
    }
    expect(renamed).toEqual([])
  })

  it('leaves the configuration the mobile builds read without resources', () => {
    expect('resources' in shared.bundle).toBe(false)
  })
})

describe('the third-party notices row', () => {
  function answer(text: string, ok = true) {
    return vi.fn(() => Promise.resolve({ ok, status: ok ? 200 : 500, text: () => Promise.resolve(text) }))
  }

  it('opens the text in a region that the keyboard reaches, and hides it again', async () => {
    const person = userEvent.setup()
    const fetched = answer('Licence: MIT\n')
    vi.stubGlobal('fetch', fetched)
    render(<Notices target={44} />)
    expect(screen.getByText(NOTICES_TITLE)).toBeInTheDocument()
    const button = screen.getByRole('button', { name: NOTICES_SHOW })
    expect(button).toHaveAttribute('aria-expanded', 'false')
    expect(fetched).not.toHaveBeenCalled()

    await person.click(button)
    const region = await screen.findByRole('region', { name: NOTICES_TITLE })
    expect(region).toHaveTextContent('Licence: MIT')
    expect(region).toHaveAttribute('tabindex', '0')
    expect(String((fetched.mock.calls as unknown[][])[0]?.[0])).toContain('companion-third-party-notices')
    expect(screen.getByRole('button', { name: NOTICES_HIDE })).toHaveAttribute('aria-expanded', 'true')

    await person.click(screen.getByRole('button', { name: NOTICES_HIDE }))
    expect(screen.getByRole('button', { name: NOTICES_SHOW })).toHaveAttribute('aria-expanded', 'false')
    await person.click(screen.getByRole('button', { name: NOTICES_SHOW }))
    expect(await screen.findByRole('region', { name: NOTICES_TITLE })).toBeInTheDocument()
    expect(fetched).toHaveBeenCalledTimes(1)
  })

  it('shows the holder of the copyright and the terms of the typeface', async () => {
    const person = userEvent.setup()
    const holder = licence.split('\n').find((line) => line.startsWith('Copyright (c)')) ?? ''
    expect(holder).toMatch(/^Copyright \(c\) \d{4}, \S/)
    vi.stubGlobal('fetch', answer(committed))
    render(<Notices target={44} />)
    await person.click(screen.getByRole('button', { name: NOTICES_SHOW }))
    const region = await screen.findByRole('region', { name: NOTICES_TITLE })
    const shown = region.textContent ?? ''
    expect(shown).toContain(`\n${holder}\n`)
    expect(region).toHaveTextContent(
      "The Kala typeface, in apps/companion/src/assets/Kala.woff and Kala.woff2, is an original work of KalaReach contributors and is licensed under this repository's BSD 3-Clause License."
    )
  })

  it('says that the text cannot be read, and asks again the next time it is opened', async () => {
    const person = userEvent.setup()
    const broken = answer('', false)
    vi.stubGlobal('fetch', broken)
    render(<Notices target={44} />)
    await person.click(screen.getByRole('button', { name: NOTICES_SHOW }))
    expect(await screen.findByText(NOTICES_FAILED)).toBeInTheDocument()
    expect(screen.queryByRole('region', { name: NOTICES_TITLE })).toBeNull()

    const again = answer('Licence: ISC\n')
    vi.stubGlobal('fetch', again)
    await person.click(screen.getByRole('button', { name: NOTICES_HIDE }))
    await person.click(screen.getByRole('button', { name: NOTICES_SHOW }))
    expect(again).toHaveBeenCalledTimes(1)
    expect(await screen.findByRole('region', { name: NOTICES_TITLE })).toHaveTextContent('Licence: ISC')
    await waitFor(() => expect(screen.queryByText(NOTICES_FAILED)).toBeNull())
  })

  it('says that it is reading while the text is on its way', async () => {
    const person = userEvent.setup()
    let finish: (value: unknown) => void = () => undefined
    vi.stubGlobal('fetch', vi.fn(() => new Promise((done) => { finish = done })))
    render(<Notices target={44} />)
    await person.click(screen.getByRole('button', { name: NOTICES_SHOW }))
    expect(screen.queryByText(NOTICES_READING)).toBeInTheDocument()
    finish({ ok: true, status: 200, text: () => Promise.resolve('Licence: Zlib\n') })
    expect(await screen.findByRole('region', { name: NOTICES_TITLE })).toHaveTextContent('Zlib')
    expect(screen.queryByText(NOTICES_READING)).toBeNull()
  })
})
