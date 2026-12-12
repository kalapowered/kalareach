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
    expect(first.commands.map((each) => each.name)).toEqual(['compact', 'model', 'review'])
    expect(first.commands.map((each) => each.summary)).toEqual([
      'Shorten the conversation so far',
      'Change the model for this session',
      'Review the current change set'
    ])
    expect(first.revision, 'the binding the answer is about').toBe('4')

    const unqualified = read(buildNotQualified)
    expect(unqualified.state).toBe('build_not_qualified')
    expect(unqualified.commands, 'the commands of a build that is not a qualified one').toEqual([])

    const none = read(noneDeclared)
    expect(none.state).toBe('none_declared')
    expect(none.commands, 'the commands of a package that declares none').toEqual([])
  })

  it('draws the marker before a name that holds none', () => {
    const reading = readTerminalCommands(listed)
    expect(COMMAND_MARKER).toBe('/')
    expect(reading?.commands.some((each) => each.name.includes(COMMAND_MARKER))).toBe(false)
    expect(commandText('compact')).toBe('/compact')
  })

  it('refuses a document outside the shape and reads nothing from it', () => {
    const refused: readonly (readonly [string, unknown])[] = [
      ['no document', null],
      ['a text', 'listed'],
      ['a list', []],
      ['an unknown state', listedWith({ state: 'qualified' })],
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
