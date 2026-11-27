/**
 * Holds the list of packed fixture areas to the repository's fixture folders.
 *
 * `scripts/fixture-areas.json` says which folders under `fixtures/` the package carries and, for
 * each folder it does not carry, why not. A folder that stands on neither side fails here, so a
 * new area of vectors is either released with the package or named as one that stays out, and is
 * never left out by being forgotten. The pack step takes its list from that file: the case that
 * reads `scripts/prepack.mjs` holds the statements the script executes, as text, and does not run
 * the pack.
 */

import { readdirSync, readFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { describe, expect, it } from 'vitest'

const repositoryRoot = join(dirname(fileURLToPath(import.meta.url)), '..', '..', '..')
const packageScripts = join(repositoryRoot, 'packages', 'protocol', 'scripts')

interface FixtureAreas {
  readonly released: string[]
  readonly not_released: Record<string, string>
}

const areas = JSON.parse(readFileSync(join(packageScripts, 'fixture-areas.json'), 'utf8')) as FixtureAreas

const folders = readdirSync(join(repositoryRoot, 'fixtures'), { withFileTypes: true })
  .filter((entry) => entry.isDirectory())
  .map((entry) => entry.name)
  .sort()

const notReleased = Object.keys(areas.not_released).sort()
const released = [...areas.released].sort()

describe('the fixture areas the protocol package carries', () => {
  it('has every folder under fixtures/ on the released list or on the list with a reason', () => {
    const unlisted = folders.filter((folder) => !released.includes(folder) && !notReleased.includes(folder))

    expect(
      unlisted,
      'these folders under fixtures/ are on neither list of packages/protocol/scripts/fixture-areas.json'
    ).toEqual([])
  })

  it('names no folder twice and no folder that does not exist', () => {
    const twice = released.filter((area, index) => released.indexOf(area) !== index)
    const both = released.filter((area) => notReleased.includes(area))
    const missing = [...released, ...notReleased].filter((area) => !folders.includes(area))

    expect({ twice, both, missing }).toEqual({ twice: [], both: [], missing: [] })
  })

  it('gives every folder it does not carry a reason', () => {
    const unexplained = notReleased.filter((area) => areas.not_released[area].trim() === '')

    expect(unexplained).toEqual([])
  })

  it('is the list the pack step reads for its dirty-tree check, its copy and its provenance', () => {
    const prepack = readFileSync(join(packageScripts, 'prepack.mjs'), 'utf8')
    const code = prepack.replace(/\/\*[\s\S]*?\*\//g, '').replace(/\/\/.*$/gm, '')

    expect(code).toMatch(
      /^const FIXTURES = JSON\.parse\(\s*readFileSync\(join\(packageDirectory, 'scripts', 'fixture-areas\.json'\), 'utf8'\)\s*\)\.released\s*$/m
    )
    expect(code.match(/\bFIXTURES\s*=(?!=)/g)).toHaveLength(1)
    expect(code).toContain('...FIXTURES.map((area) => `fixtures/${area}`)')
    expect(code).toContain('for (const area of FIXTURES)')
    expect(code).toContain('fixtures: FIXTURES')
  })

  it('is the list the packages page states', () => {
    const page = readFileSync(join(repositoryRoot, 'docs', 'releases', 'packages.md'), 'utf8')
    const row = page.split('\n').find((line) => line.startsWith('| `kalareach-protocol-'))
    const stated = /under `fixtures\/` for the (.+?) areas/.exec(row ?? '')?.[1] ?? ''
    const named = [...stated.matchAll(/`([^`]+)`/g)].map((match) => match[1]).sort()

    expect(named).toEqual(released)
  })
})
