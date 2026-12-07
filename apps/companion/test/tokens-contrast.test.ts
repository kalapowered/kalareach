/**
 * The contrast of every text token on every surface it is set on, in light, in dark and in high
 * contrast, read from `styles/tokens.css` itself.
 *
 * A token that is changed to a value that reads badly on a surface it is used on fails here with the
 * pair named, before anyone has to see it. Text needs 4.5 to 1; the outline of a control and the dot
 * of a status need 3 to 1.
 */

import { describe, expect, it } from 'vitest'

const sheets = import.meta.glob('../src/styles/tokens.css', { query: '?raw', import: 'default', eager: true })
const source = String(sheets['../src/styles/tokens.css'] ?? '').replace(/\/\*[\s\S]*?\*\//g, '')

/** The declarations of the first block that opens with `selector`, in `text`, by property. */
function declarations(text: string, selector: string): Record<string, string> {
  const start = text.indexOf(`${selector} {`)
  if (start < 0) throw new Error(`no block for ${selector}`)
  const open = text.indexOf('{', start)
  const close = text.indexOf('}', open)
  const out: Record<string, string> = {}
  for (const match of text.slice(open + 1, close).matchAll(/(--[a-z0-9-]+)\s*:\s*([^;]+);/g)) {
    out[match[1]] = match[2].trim()
  }
  return out
}

const block = (selector: string): Record<string, string> => declarations(source, selector)

/** The block that opens with `selector` after the media query `query`. */
function blockIn(query: string, selector: string): Record<string, string> {
  const from = source.indexOf(query)
  if (from < 0) throw new Error(`no media query ${query}`)
  return declarations(source.slice(from), selector)
}

const light = block(':root')
const dark = { ...light, ...block(":root[data-theme='dark']") }
const lightMore = { ...light, ...blockIn('@media (prefers-contrast: more)', ':root') }
const darkMore = { ...dark, ...blockIn('@media (prefers-contrast: more)', ":root[data-theme='dark']") }

function resolve(theme: Record<string, string>, name: string, depth = 0): string {
  const value = theme[name]
  if (value === undefined) throw new Error(`${name} is not defined`)
  const reference = /^var\((--[a-z0-9-]+)\)$/.exec(value)
  if (reference === null) return value
  if (depth > 8) throw new Error(`${name} refers to itself`)
  return resolve(theme, reference[1], depth + 1)
}

function luminance(hex: string): number {
  const match = /^#([0-9a-f]{6})$/i.exec(hex)
  if (match === null) throw new Error(`${hex} is not a six-digit colour`)
  const channels = [0, 2, 4].map((at) => {
    const value = parseInt(match[1].slice(at, at + 2), 16) / 255
    return value <= 0.03928 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4
  })
  return 0.2126 * channels[0] + 0.7152 * channels[1] + 0.0722 * channels[2]
}

function contrast(theme: Record<string, string>, ink: string, ground: string): number {
  const a = luminance(resolve(theme, ink))
  const b = luminance(resolve(theme, ground))
  return (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05)
}

const surfaces = ['--bg', '--surface', '--raised', '--subtle', '--sidebar']
const statuses = ['needs', 'working', 'done', 'failed', 'offline']

/** Every pair of text and surface that the interface sets, with the least contrast it may have. */
const textPairs: Array<[string, string, number]> = [
  ...surfaces.flatMap((surface): Array<[string, string, number]> => [
    ['--text', surface, 4.5],
    ['--muted', surface, 4.5],
    ['--faint', surface, 4.5]
  ]),
  ...['--bg', '--raised', '--surface'].flatMap((surface): Array<[string, string, number]> => [
    ['--accent', surface, 4.5],
    ['--danger', surface, 4.5],
    ['--success', surface, 4.5]
  ]),
  ['--accent', '--accent-soft', 4.5],
  ['--primary-text', '--primary', 4.5],
  ['--primary-text', '--primary-hover', 4.5],
  ['--on-accent', '--accent', 4.5],
  ['--on-success', '--success', 4.5],
  ['--warning', '--warning-soft', 4.5],
  ['--danger', '--danger-soft', 4.5],
  ['--success', '--success-soft', 4.5],
  ...statuses.map((status): [string, string, number] => [`--status-${status}-text`, `--status-${status}-bg`, 4.5])
]

/** Non-text parts: the outline of a control and the dot of a status. */
const shapePairs: Array<[string, string, number]> = [
  ['--control-line', '--bg', 3],
  ['--control-line', '--raised', 3],
  ['--control-line', '--surface', 3],
  ...statuses.map((status): [string, string, number] => [`--status-${status}-dot`, `--status-${status}-bg`, 3])
]

const themes: Array<[string, Record<string, string>]> = [
  ['light', light],
  ['dark', dark],
  ['light high contrast', lightMore],
  ['dark high contrast', darkMore]
]

describe('the contrast of the tokens', () => {
  for (const [name, theme] of themes) {
    it(`keeps 4.5 to 1 for every text on its surface in ${name}`, () => {
      const short = textPairs
        .map(([ink, ground, least]) => ({ ink, ground, least, ratio: contrast(theme, ink, ground) }))
        .filter(({ ratio, least }) => ratio < least)
        .map(({ ink, ground, ratio }) => `${ink} on ${ground} is ${ratio.toFixed(2)}`)
      expect(short).toEqual([])
    })

    it(`keeps 3 to 1 for every outline and status dot in ${name}`, () => {
      const short = shapePairs
        .map(([ink, ground, least]) => ({ ink, ground, least, ratio: contrast(theme, ink, ground) }))
        .filter(({ ratio, least }) => ratio < least)
        .map(({ ink, ground, ratio }) => `${ink} on ${ground} is ${ratio.toFixed(2)}`)
      expect(short).toEqual([])
    })
  }

  it('keeps the outlines of a control and the quiet text at full strength in high contrast', () => {
    expect(contrast(lightMore, '--line', '--bg')).toBeGreaterThanOrEqual(7)
    expect(contrast(darkMore, '--line', '--bg')).toBeGreaterThanOrEqual(7)
    expect(resolve(lightMore, '--faint')).toBe(resolve(lightMore, '--text'))
    expect(resolve(darkMore, '--faint')).toBe(resolve(darkMore, '--text'))
  })

  it('sets the type at 17 px for the body and never under 12 px', () => {
    expect(light['--text-body']).toBe('1.0625rem')
    expect(Number.parseFloat(light['--text-caption'] ?? '0')).toBeGreaterThanOrEqual(0.75)
    expect(Number.parseFloat(light['--text-small'] ?? '0')).toBeGreaterThanOrEqual(0.75)
  })
})
