/**
 * The page's reader of what an agent says of its own terminal commands. It takes a document of the
 * shape that the host's read answers and refuses every other: a refused document shows nothing.
 */

import { describe, expect, it } from 'vitest'

import buildNotQualified from '../../../fixtures/agent-terminal-commands/build_not_qualified.json'
import listed from '../../../fixtures/agent-terminal-commands/listed.json'
import noneDeclared from '../../../fixtures/agent-terminal-commands/none_declared.json'
import {
  commandText,
  COMMAND_MARKER,
  readTerminalCommands,
  type TerminalCommandsReading
} from '../src/model/terminal-commands'

/** A document of the listed state, with `change` laid over it. */
function listedWith(change: Record<string, unknown>): unknown {
  return { ...listed, ...change }
}

/** A list with the entries given. */
function entries(...each: readonly unknown[]): unknown {
  return listedWith({ commands: each })
}

describe('the reader of the terminal commands an agent declares', () => {
  it('reads a document of each of the three states from one folder of fixtures', () => {
    const read = (document: unknown): TerminalCommandsReading => {
      const reading = readTerminalCommands(document)
      if (reading === null) throw new Error('the reader refused a document of the fixtures folder')
      return reading
    }
    const first = read(listed)
    expect(first.state).toBe('listed')
    expect(first.commands.map((each) => each.name)).toEqual(['help', 'compact'])
    expect(first.commands.map((each) => each.summary)).toEqual([
      'Shows the shortcuts the agent takes.',
      'Shortens the conversation so far.'
    ])
    expect(first.revision, 'the binding the answer is about').toBe('1')

    const unqualified = read(buildNotQualified)
    expect(unqualified.state).toBe('build_not_qualified')
    expect(unqualified.commands, 'the commands of a build that is not a qualified one').toEqual([])

    const none = read(noneDeclared)
    expect(none.state).toBe('none_declared')
    expect(none.commands, 'the commands of a package that declares none').toEqual([])
  })

  it('checks every binding field and accepts the full counter and identifier ranges', () => {
    const full = {
      binding_revision: '18446744073709551615',
      thread_id: 'é'.repeat(128),
      turn_id: 'turn',
      profile_id: 'profile',
      mode: 'gateway',
      rich_mutations_suspended: true,
      suspension_reason: 'The gateway is recovering.'
    }
    const read = (fields: Record<string, unknown>) => readTerminalCommands(listedWith({ binding: fields }))
    expect(read(full)).toEqual({ state: 'listed', commands: listed.commands, revision: full.binding_revision })
    expect(read({ ...full, mode: 'native_terminal', binding_revision: '0' })?.revision).toBe('0')
    for (const key of Object.keys(full)) {
      const partial: Record<string, unknown> = { ...full }
      delete partial[key]
      expect(read(partial), key).toBeNull()
    }
    for (const change of [
      { extra: false }, { mode: 'unknown' }, { rich_mutations_suspended: 0 }, { suspension_reason: [] },
      { thread_id: '' }, { turn_id: 1 }, { profile_id: 'a\n' }, { turn_id: '\udfff' },
      { thread_id: full.thread_id + 'x' }, { profile_id: 'a'.repeat(257) }
    ]) {
      expect(read({ ...full, ...change }), JSON.stringify(change)).toBeNull()
    }
    for (const revision of ['18446744073709551616', '100000000000000000000', '01', '', '-1', '1.0', '1\n']) {
      expect(read({ ...full, binding_revision: revision }), revision).toBeNull()
    }
  })

  it('accepts exactly the printable slash command alphabet and keeps case distinct', () => {
    for (let code = 0; code < 128; code++) {
      const name = String.fromCharCode(code)
      const allowed = code >= 33 && code <= 126 && code !== 36 && code !== 47
      expect(readTerminalCommands(entries({ name, summary: 'Help' })) !== null, String(code)).toBe(allowed)
    }
    const commands = ['Help', 'help', 'a'.repeat(64)].map((name) => ({ name, summary: '𐐀'.repeat(1000) }))
    expect(readTerminalCommands(entries(...commands))?.commands).toEqual(commands)
    for (const name of ['é', 'a$b', '\u2800', '\u3164', '\ufe0f', '\u0301', 'a'.repeat(65)]) {
      expect(readTerminalCommands(entries({ name, summary: 'Help' })), name).toBeNull()
    }
  })

  it('counts summary scalars and excludes the characters the SDK refuses', () => {
    for (const summary of [
      '', 'a'.repeat(1001), '𐐀'.repeat(1001), '\ud800', '\u0085', '\u00ad', '\u061c',
      '\u200b', '\u200f', '\u2028', '\u2029', '\u202e', '\u2060', '\u2064', '\u2066', '\u206f', '\ufeff', '\ufff9', '\ufffb'
    ]) {
      expect(readTerminalCommands(entries({ name: 'help', summary })), JSON.stringify(summary)).toBeNull()
    }
    const command = { name: 'help', summary: 'A\u00a0B\u0600' }
    expect(readTerminalCommands(entries(command))?.commands).toEqual([command])
  })

  it('checks the count and compact UTF-8 size including JSON escapes', () => {
    const many = Array.from({ length: 64 }, (_, i) => ({ name: String(i), summary: 'Help' }))
    expect(readTerminalCommands(entries(...many))?.commands).toEqual(many)
    expect(readTerminalCommands(entries(...many, { name: 'last', summary: 'Help' }))).toBeNull()

    const commands = many.slice(0, 32).map(({ name }) => ({ name, summary: 'é"'.repeat(500) }))
    const tail = { name: 'last', summary: '' }
    commands.push(tail)
    const bytes = () => new TextEncoder().encode(JSON.stringify(commands)).length
    tail.summary = 'x'.repeat(65536 - bytes())
    expect(bytes()).toBe(65536)
    expect(readTerminalCommands(entries(...commands))?.commands).toEqual(commands)
    tail.summary += 'x'
    expect(bytes()).toBe(65537)
    expect(readTerminalCommands(entries(...commands))).toBeNull()
  })

  it('draws the marker before a name that holds none', () => {
    const reading = readTerminalCommands(listed)
    expect(COMMAND_MARKER).toBe('/')
    expect(reading?.commands.some((each) => each.name.includes(COMMAND_MARKER))).toBe(false)
    expect(commandText('compact')).toBe('/compact')
  })

  it('refuses a document outside the shape and reads nothing from it', () => {
    const refused: readonly (readonly [string, unknown])[] = [
      ['an extra result field', listedWith({ extra: true })],
      ['an extra command field', entries({ name: 'help', summary: 'Help', input: 'help' })],
      ['a listed state without commands', entries()],
      ['no document', null],
      ['a text', 'listed'],
      ['a list', []],
      ['an unknown state', listedWith({ state: 'qualified' })],
      ['an unknown state with no commands', listedWith({ state: 'hidden', commands: [] })],
      ['no state', listedWith({ state: undefined })],
      ['no binding', listedWith({ binding: undefined })],
      ['a binding with no revision', listedWith({ binding: { ...listed.binding, binding_revision: 4 } })],
      ['commands that are not a list', listedWith({ commands: 'compact' })],
      ['a command that is not a record', entries('compact')],
      ['a name with the marker before it', entries({ name: '/compact', summary: 'Shorten' })],
      ['a name with the marker inside it', entries({ name: 'com/pact', summary: 'Shorten' })],
      ['a name with a space', entries({ name: 'com pact', summary: 'Shorten' })],
      ['a name with a tab', entries({ name: 'com\tpact', summary: 'Shorten' })],
      ['a name with a line break', entries({ name: 'compact\n', summary: 'Shorten' })],
      ['a name with a carriage return', entries({ name: 'compact\r', summary: 'Shorten' })],
      ['a name with a control character', entries({ name: 'comp\u0007act', summary: 'Shorten' })],
      ['a name with a character that has no width', entries({ name: 'com​pact', summary: 'Shorten' })],
      ['an empty name', entries({ name: '', summary: 'Shorten' })],
      ['a name that is not a text', entries({ name: 7, summary: 'Shorten' })],
      ['a summary that is not a text', entries({ name: 'compact', summary: 7 })],
      ['a summary with a control character', entries({ name: 'compact', summary: 'Short\u001ben' })],
      ['a summary that turns the text round', entries({ name: 'compact', summary: 'Shorten‮' })],
      [
        'two commands of one name',
        entries({ name: 'compact', summary: 'Shorten' }, { name: 'compact', summary: 'Again' })
      ],
      [
        'commands under a state that lists none',
        { ...buildNotQualified, commands: [{ name: 'compact', summary: 'Shorten' }] }
      ],
      ['commands under a package that declares none', { ...noneDeclared, commands: [{ name: 'a', summary: 'b' }] }]
    ]
    for (const [what, document] of refused) {
      expect(readTerminalCommands(document), `what the reader makes of ${what}`).toBeNull()
    }
  })

  it('keeps a name that holds a hyphen, a dot or a digit, and a summary that holds spaces', () => {
    const reading = readTerminalCommands(
      entries({ name: 'add-dir.2', summary: 'Add a folder to the session, then go on' })
    )
    expect(reading?.commands).toEqual([{ name: 'add-dir.2', summary: 'Add a folder to the session, then go on' }])
  })
})
