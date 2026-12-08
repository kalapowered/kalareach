/**
 * The iOS launch check looks for the labels of the first launch's first page on the simulator's
 * screen (`scripts/ios-app-launch.sh` keeps them in one list). A page that stops saying one of them
 * must turn this case red where the unit cases run, and not the hosted job that starts the
 * application hours later.
 *
 * A fresh install has no host paired, so the application opens on the first page of the first
 * launch. The page draws one more control where the device offers a camera, so it is rendered in
 * both states, and each label must hold in each.
 */

import { cleanup, render, screen } from '@testing-library/react'
import { readFileSync } from 'node:fs'
import { cwd } from 'node:process'
import { afterEach, describe, expect, it } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { Shell } from '../../src/mobile/entry'

afterEach(cleanup)

/** The labels the script reads off the screen: the lines of its `first_page_labels` list. */
function launchCheckLabels(): string[] {
  const lines = readFileSync(`${cwd()}/../../scripts/ios-app-launch.sh`, 'utf8').split('\n')
  const start = lines.indexOf('first_page_labels=(')
  const end = lines.indexOf(')', start)
  expect(start, 'the script holds a list of labels').toBeGreaterThanOrEqual(0)
  expect(end, 'the list of labels ends').toBeGreaterThan(start)
  return lines.slice(start + 1, end).map((line) => line.trim().replace(/^"(.*)"$/, '$1'))
}

describe("the labels of the iOS launch check on a fresh install's first page", () => {
  it('are at least two', () => {
    expect(launchCheckLabels().length).toBeGreaterThanOrEqual(2)
  })

  it.each([
    ['no camera offered', { camera: false, photo: false }],
    ['a camera offered', { camera: true, photo: true }]
  ])('are each a whole line of the page, once, with %s', async (_state, sources) => {
    const labels = launchCheckLabels()
    const { port, controls } = fakeHost()
    controls.setPairing({ sources })
    render(
      <AppProvider port={port}>
        <Shell surface="ios" />
      </AppProvider>
    )
    await screen.findByRole('main')
    for (const label of labels) {
      expect(screen.queryAllByText(label, { exact: true }).length, `the page shows "${label}" once`).toBe(1)
    }
  })
})
