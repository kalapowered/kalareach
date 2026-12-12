/**
 * The phone's Back has one owner: its stack of open surfaces, closed from the top by the host port's
 * Back event. Nothing in the interface's sources holds a history entry or listens for the browser's own
 * moves, one module owns the native Back channel, and one caller subscribes to
 * the host port's Back.
 *
 * This is a FENCE against the ordinary forms. The forms that this check does not inspect are listed
 * once, as `NOT_INSPECTED` below, and the lint rules of `eslint.config.js` and their plants do not
 * inspect them either; the cases at the end of this file hold each of them unread. The forms that ARE
 * read: a dot or a bracket with a literal name, the bare global call, a template literal as the event's
 * name, every assignment operator on a handler property, a write of the location's hash and its assign
 * call, any call on the navigation interface, and the plugin listener call with the Back event's name.
 *
 * This reads the sources, not a page. The cases below the real reads draw each refused form and a form
 * that is not refused beside it, so the reads cannot pass for nothing. The lint rules of
 * `eslint.config.js` read the same forms, each branch of a selector with a plant in
 * `test/lint-plants/back-owner.ts`.
 */

import { readFileSync, readdirSync } from 'node:fs'
import { cwd } from 'node:process'

import ts from 'typescript'
import { describe, expect, it } from 'vitest'

/** The one module that owns the Android Back channel, by its path under `src`. */
const BACK_EVENT_FILE = 'host/tauri.ts'
/** The one module that subscribes to the host port's Back (the stack of open surfaces), by its path under `src`. */
const SUBSCRIBER_FILE = 'components/back-stack.tsx'

const BACK_EVENT_NAME = 'onBackButtonPress'
/** The host port's member for the Back: a name that no component's prop uses, so a prop can be called freely. */
const PORT_BACK_MEMBER = 'onPlatformBack'
const HISTORY_CALLS = new Set(['pushState', 'replaceState', 'go', 'back', 'forward'])
const BROWSER_MOVES = new Set(['popstate', 'hashchange'])
const MOVE_HANDLERS = new Set(['onpopstate', 'onhashchange'])
const LISTENER_CALLS = new Set(['addEventListener', 'removeEventListener'])

/**
 * The forms that this check does not inspect, listed once: each as its name and a source that has it.
 * The lint rules of `eslint.config.js` and their plants do not inspect them either. The cases at the end
 * of this file hold that the read lets each of them pass.
 */
const NOT_INSPECTED: readonly (readonly [form: string, text: string])[] = [
  ['an alias of the history', 'const h = window.history; h.back()'],
  ['a name that is computed', 'history[name]()'],
  ['an event name held in a variable', 'window.addEventListener(kind, handler)'],
  ['a destructured port', 'const { onPlatformBack } = port; onPlatformBack(handler)'],
  ['a call made through Reflect', 'Reflect.apply(history.back, history, [])'],
  ['a history call made through call', 'history.pushState.call(history, {}, "")'],
  ['a write of the location’s address', 'location.href = "#open"'],
  ['a write of the location’s search', 'location.search = "?q=1"'],
  ['a write of the location itself', 'location = "#open"'],
  ['the location’s replace call', 'location.replace("#open")'],
  ['a link to a fragment', '<a href="#open">Open</a>']
]

type Kind =
  /** A call that holds a history entry or moves the page: the history's calls, the location, the navigation. */
  | 'history'
  /** A listener or a handler of the browser's own moves. */
  | 'listener'
  /** The Back event's name, written anywhere. */
  | 'back-event'
  /** A request for the Tauri Back event. */
  | 'back-request'
  /** A call of the host port's member for the Back. */
  | 'subscription'

interface Found {
  readonly kind: Kind
  readonly what: string
}

/** What a member is read by: the identifier after a dot, or the string literal in a bracket. */
function memberName(node: ts.Node): string | undefined {
  if (ts.isPropertyAccessExpression(node)) return node.name.text
  if (ts.isElementAccessExpression(node) && ts.isStringLiteral(node.argumentExpression)) {
    return node.argumentExpression.text
  }
  return undefined
}

/** The name of a global or of a member of any object. */
function nameOf(node: ts.Node): string | undefined {
  return ts.isIdentifier(node) ? node.text : memberName(node)
}

/** What a call or a write is made on, when it is made on a member (by a dot or by any bracket). */
function holderOf(node: ts.Node): ts.Node | undefined {
  return ts.isPropertyAccessExpression(node) || ts.isElementAccessExpression(node) ? node.expression : undefined
}

/** The text of an event's name where it is written out: a string, or a template literal. */
function textOf(node: ts.Node | undefined): string | undefined {
  if (node === undefined) return undefined
  if (ts.isStringLiteral(node) || ts.isNoSubstitutionTemplateLiteral(node)) return node.text
  if (ts.isTemplateExpression(node)) return node.head.text
  return undefined
}

/** What a call does with the history, the location, the navigation, the browser's moves and the Back. */
function readCall(call: ts.CallExpression): Found[] {
  const callee = call.expression
  const name = nameOf(callee)
  const holder = holderOf(callee)
  const holderName = holder === undefined ? undefined : nameOf(holder)
  const found: Found[] = []
  if (name !== undefined && HISTORY_CALLS.has(name) && holderName === 'history') {
    found.push({ kind: 'history', what: `history.${name}` })
  }
  if (name === 'assign' && holderName === 'location') {
    found.push({ kind: 'history', what: 'location.assign' })
  }
  if (holderName === 'navigation') {
    found.push({ kind: 'history', what: `navigation.${name ?? '[]'}` })
  }
  const event = textOf(call.arguments.at(0))
  if (name !== undefined && LISTENER_CALLS.has(name) && event !== undefined && BROWSER_MOVES.has(event)) {
    found.push({ kind: 'listener', what: `${name}('${event}')` })
  }
  const namesBackButton = call.arguments.slice(0, 2).some((argument) => textOf(argument) === 'back-button')
  if (name === BACK_EVENT_NAME || (name === 'addPluginListener' && namesBackButton)) {
    found.push({ kind: 'back-request', what: name ?? BACK_EVENT_NAME })
  }
  if (holder !== undefined && name === PORT_BACK_MEMBER) {
    found.push({ kind: 'subscription', what: PORT_BACK_MEMBER })
  }
  return found
}

/** What a write does: set a handler of the browser's moves, or the location's hash, by any assignment operator. */
function readWrite(write: ts.BinaryExpression): Found[] {
  const target = write.left
  const name = nameOf(target)
  const holder = holderOf(target)
  const found: Found[] = []
  if (name !== undefined && MOVE_HANDLERS.has(name)) {
    found.push({ kind: 'listener', what: name })
  }
  if (name === 'hash' && holder !== undefined && nameOf(holder) === 'location') {
    found.push({ kind: 'history', what: 'location.hash' })
  }
  return found
}

/** Whether a node writes the Back event's name: an identifier, a string or a piece of a template. */
function writesBackEvent(node: ts.Node): boolean {
  if (ts.isIdentifier(node)) return node.text === BACK_EVENT_NAME || node.text === 'krBackState'
  if (ts.isStringLiteral(node) || ts.isTemplateLiteralToken(node)) return node.text === BACK_EVENT_NAME || node.text === 'krBackState'
  return false
}

/** What a source does with the browser's history, its moves, the framework's Back event and the host port's Back. */
function readUses(file: string, text: string): Found[] {
  const kind = file.endsWith('x') ? ts.ScriptKind.TSX : ts.ScriptKind.TS
  const source = ts.createSourceFile(file, text, ts.ScriptTarget.Latest, true, kind)
  const found: Found[] = []
  const visit = (node: ts.Node): void => {
    if (ts.isCallExpression(node)) found.push(...readCall(node))
    if (
      ts.isBinaryExpression(node) &&
      node.operatorToken.kind >= ts.SyntaxKind.FirstAssignment &&
      node.operatorToken.kind <= ts.SyntaxKind.LastAssignment
    ) {
      found.push(...readWrite(node))
    }
    if (writesBackEvent(node)) found.push({ kind: 'back-event', what: BACK_EVENT_NAME })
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

/** The path under `src` of every source that has a use of this kind, once for each use. */
function filesWith(...kinds: Kind[]): string[] {
  return sources().flatMap(({ file, text }) =>
    readUses(file, text)
      .filter((use) => kinds.includes(use.kind))
      .map(() => file)
  )
}

describe('the interface’s sources', () => {
  it('are read whole', () => {
    expect(sources().length, 'the read found the sources').toBeGreaterThan(100)
  })

  it('hold no history entry and listen for no move of the browser', () => {
    const offending = sources().flatMap(({ file, text }) =>
      readUses(file, text)
        .filter((use) => use.kind === 'history' || use.kind === 'listener')
        .map((use) => `${file}: ${use.what}`)
    )
    expect(offending).toEqual([])
  })

  it('name the native Back channel in one module alone', () => {
    expect([...new Set(filesWith('back-event', 'back-request'))]).toEqual([BACK_EVENT_FILE])
  })

  it('never subscribe to the Tauri Back event', () => {
    expect(filesWith('back-request')).toEqual([])
  })

  it('subscribe to the host port’s Back from exactly one caller, the stack’s own file', () => {
    expect(filesWith('subscription')).toEqual([SUBSCRIBER_FILE])
  })
})

describe('the read of the sources', () => {
  const kinds = (text: string): Kind[] => readUses('probe.ts', text).map((use) => use.kind).sort()

  it.each([
    ['history.pushState({}, "", "/")', ['history']],
    ['window.history.replaceState(null, "", "/")', ['history']],
    ['window.history.back()', ['history']],
    ['history.go(-1)', ['history']],
    ['globalThis.history.forward()', ['history']],
    ['history["go"](-1)', ['history']],
    ['window["history"]["back"]()', ['history']],
    ['location.hash = "#open"', ['history']],
    ['window.location["hash"] = "#open"', ['history']],
    ['location.hash += "&open"', ['history']],
    ['location.assign("#open")', ['history']],
    ['window.location.assign("#open")', ['history']],
    ['navigation.navigate("#open")', ['history']],
    ['window.navigation.back()', ['history']],
    ['navigation["traverseTo"](key)', ['history']],
    ['navigation[name]()', ['history']],
    ['window.addEventListener("popstate", () => undefined)', ['listener']],
    ['window.removeEventListener("hashchange", handler)', ['listener']],
    ['addEventListener("popstate", handler)', ['listener']],
    ['window.addEventListener(`hashchange`, handler)', ['listener']],
    ['window["removeEventListener"]("popstate", handler)', ['listener']],
    ['window.onpopstate = null', ['listener']],
    ['window.onhashchange ??= handler', ['listener']],
    ['window.onpopstate ||= handler', ['listener']],
    ['window["onhashchange"] = handler', ['listener']],
    ['onpopstate = handler', ['listener']],
    ['window.krBackState', ['back-event']],
    ['void onBackButtonPress(() => undefined)', ['back-event', 'back-request']],
    ['app.onBackButtonPress(() => undefined)', ['back-event', 'back-request']],
    ['app["onBackButtonPress"](() => undefined)', ['back-event', 'back-request']],
    ['import { onBackButtonPress } from "x"', ['back-event']],
    ['void addPluginListener("app", "back-button", handler)', ['back-request']],
    ['plugins.addPluginListener("app", `back-button`, handler)', ['back-request']],
    ['port.onPlatformBack(handler)', ['subscription']],
    ['host["onPlatformBack"](handler)', ['subscription']]
  ] as const)('refuses %s', (text, expected) => {
    expect(kinds(text)).toEqual(expected)
  })

  it.each([
    'const rows = session.history.length',
    'const last = session.history.at(-1)',
    'history["length"]',
    'window.addEventListener("keydown", () => undefined)',
    'window.addEventListener(`keydown`, handler)',
    'window.onclick = handler',
    'router.back()',
    'const words = "history.back() and popstate"',
    '// history.pushState is not used here',
    'window.history.length',
    'const here = location.hash',
    'const query = location.search',
    'location.reload()',
    'const entry = navigation.currentEntry',
    'void addPluginListener("app", "resume", handler)',
    'onPlatformBack(handler)',
    'onBack(handler)',
    'props.onBack(handler)',
    'props["onBack"]()',
    'const props = { onBack: handler }'
  ])('lets %s be', (text) => {
    expect(kinds(text)).toEqual([])
  })

  // The forms that this check does not inspect: the one list above, each read as a page's source.
  it.each(NOT_INSPECTED)('does not inspect %s', (_form, text) => {
    expect(readUses('probe.tsx', text)).toEqual([])
  })
})
