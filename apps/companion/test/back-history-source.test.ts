/**
 * The phone's Back has one owner: its stack of open surfaces, closed from the top by the host port's
 * Back event. Nothing in the interface's sources holds a history entry or listens for the browser's own
 * moves, and one file asks the framework for the Back event.
 *
 * This reads the sources, not a page. The cases below the real reads draw each refused form and each
 * form that is not refused, so the reads cannot pass for nothing.
 */

import { readFileSync, readdirSync } from 'node:fs'
import { cwd } from 'node:process'

import ts from 'typescript'
import { describe, expect, it } from 'vitest'

/** The one file that asks the framework for the Back event, by its path under `src`. */
const BACK_EVENT_FILE = 'host/back-event.ts'

const HISTORY_CALLS = new Set(['pushState', 'replaceState', 'go', 'back', 'forward'])
const BROWSER_MOVES = new Set(['popstate', 'hashchange'])

interface Found {
  readonly kind: 'history' | 'listener' | 'back-event'
  readonly what: string
}

/** What a source does with the browser's history, its moves and the framework's Back event. */
function readUses(file: string, text: string): Found[] {
  const kind = file.endsWith('x') ? ts.ScriptKind.TSX : ts.ScriptKind.TS
  const source = ts.createSourceFile(file, text, ts.ScriptTarget.Latest, true, kind)
  const found: Found[] = []
  const visit = (node: ts.Node): void => {
    if (ts.isCallExpression(node) && ts.isPropertyAccessExpression(node.expression)) {
      const call = node.expression
      const name = call.name.text
      const holder = call.expression
      const onHistory =
        (ts.isIdentifier(holder) && holder.text === 'history') ||
        (ts.isPropertyAccessExpression(holder) && holder.name.text === 'history')
      if (onHistory && HISTORY_CALLS.has(name)) found.push({ kind: 'history', what: `history.${name}` })
      const first = node.arguments.at(0)
      if (
        (name === 'addEventListener' || name === 'removeEventListener') &&
        first !== undefined &&
        ts.isStringLiteralLike(first) &&
        BROWSER_MOVES.has(first.text)
      ) {
        found.push({ kind: 'listener', what: `${name}('${first.text}')` })
      }
    }
    if (
      ts.isBinaryExpression(node) &&
      node.operatorToken.kind === ts.SyntaxKind.EqualsToken &&
      ts.isPropertyAccessExpression(node.left) &&
      /^on(popstate|hashchange)$/.test(node.left.name.text)
    ) {
      found.push({ kind: 'listener', what: node.left.name.text })
    }
    if (ts.isIdentifier(node) && node.text === 'onBackButtonPress') {
      found.push({ kind: 'back-event', what: 'onBackButtonPress' })
    }
    ts.forEachChild(node, visit)
  }
  visit(source)
  return found
}

/** Every file under `folder`: a name that cannot be listed as a folder is a file. */
function filesUnder(folder: string): string[] {
  let names: string[]
  try {
    names = readdirSync(folder)
  } catch {
    return [folder]
  }
  return names.flatMap((name) => filesUnder(`${folder}/${name}`))
}

/** Every source of the interface, by its path under `src` with forward slashes, and what it says. */
function sources(): { readonly file: string; readonly text: string }[] {
  // The tests run from the interface's own folder, as the other reads of its sources assume.
  const root = `${cwd()}/src`
  return filesUnder(root)
    .filter((file) => /\.(ts|tsx)$/.test(file))
    .map((file) => ({ file: file.slice(root.length + 1), text: readFileSync(file, 'utf8') }))
}

describe('the interface’s sources', () => {
  it('hold no history entry and listen for no move of the browser', () => {
    const files = sources()
    expect(files.length, 'the read found the sources').toBeGreaterThan(100)
    const offending = files.flatMap(({ file, text }) =>
      readUses(file, text)
        .filter((use) => use.kind !== 'back-event')
        .map((use) => `${file}: ${use.what}`)
    )
    expect(offending).toEqual([])
  })

  it('ask the framework for the Back event in one file', () => {
    const asking = sources()
      .filter(({ file, text }) => readUses(file, text).some((use) => use.kind === 'back-event'))
      .map(({ file }) => file)
    expect(asking).toEqual([BACK_EVENT_FILE])
  })
})

describe('the read of the sources', () => {
  const kinds = (text: string): string[] => readUses('probe.ts', text).map((use) => use.kind)

  it.each([
    ['history.pushState({}, "", "/")', ['history']],
    ['window.history.replaceState(null, "", "/")', ['history']],
    ['window.history.back()', ['history']],
    ['history.go(-1)', ['history']],
    ['globalThis.history.forward()', ['history']],
    ['window.addEventListener("popstate", () => undefined)', ['listener']],
    ['window.removeEventListener("hashchange", handler)', ['listener']],
    ['window.onpopstate = null', ['listener']],
    ['void onBackButtonPress(() => undefined)', ['back-event']],
    ['app.onBackButtonPress(() => undefined)', ['back-event']]
  ] as const)('refuses %s', (text, expected) => {
    expect(kinds(text)).toEqual(expected)
  })

  it.each([
    'const rows = session.history.length',
    'const last = session.history.at(-1)',
    'window.addEventListener("keydown", () => undefined)',
    'router.back()',
    'const words = "history.back() and popstate"',
    '// history.pushState is not used here',
    'window.history.length'
  ])('lets %s be', (text) => {
    expect(kinds(text)).toEqual([])
  })
})
