/**
 * What an agent says of its own terminal commands, as the host's read of them answers.
 *
 * The commands are the ones that a person types at the agent's own input line. A package declares
 * them, and the host lists them only for a build that the package is qualified for. The page draws
 * them and presses none: an entry shows the session's terminal and writes nothing to it.
 *
 * The answer is text that a package wrote, shown on a device that is paired. The reader takes a
 * document of the shape and refuses every other: a refused document shows nothing.
 */

/**
 * The marker drawn before a command's name. A declared name holds none: both bundled agents begin a
 * command with it, and the page draws it. This is the one place that says what it is; it is a limit of
 * the page for an agent whose commands begin otherwise.
 */
export const COMMAND_MARKER = '/'

/** Which of three holds: the commands follow; the build is not a qualified one; the package declares none. */
export type TerminalCommandsState = 'listed' | 'build_not_qualified' | 'none_declared'

/** One command: its name without the marker, and what it does, for a person. */
export interface TerminalCommand {
  readonly name: string
  readonly summary: string
}

/** What the reader keeps of one answer. */
export interface TerminalCommandsReading {
  readonly state: TerminalCommandsState
  /** The commands, in the order the host gave them; empty unless the state is `listed`. */
  readonly commands: readonly TerminalCommand[]
  /** The revision of the binding that the answer is about. */
  readonly revision: string
}

/** What the session keeps of one read of an instance's terminal commands. */
export interface TerminalCommandsRead {
  /** The instance that was read. */
  readonly instance: string
  /** The binding revision that the read was made under: another revision reads again. */
  readonly revision: string
  /** What the reader kept, or null where the host did not answer the read or the document was outside the shape. */
  readonly reading: TerminalCommandsReading | null
}

const STATES: readonly string[] = ['listed', 'build_not_qualified', 'none_declared']

/** A control character, a character of the format class (the ones that turn text round or have no width), or white space. */
const NOT_IN_A_NAME = /[\p{Cc}\p{Cf}\p{Z}\s]/u

/** A control character, or a character of the format class. */
const NOT_IN_A_SUMMARY = /[\p{Cc}\p{Cf}]/u

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

/** The command that `entry` holds, or null where it is not one. */
function commandOf(entry: unknown): TerminalCommand | null {
  if (!isRecord(entry)) return null
  const { name, summary } = entry
  if (typeof name !== 'string' || typeof summary !== 'string') return null
  if (name === '' || name.includes(COMMAND_MARKER) || NOT_IN_A_NAME.test(name)) return null
  if (NOT_IN_A_SUMMARY.test(summary)) return null
  return { name, summary }
}

/** Reads one answer of the host, or gives null where the document is outside the shape. */
export function readTerminalCommands(document: unknown): TerminalCommandsReading | null {
  if (!isRecord(document)) return null
  const { binding, state, commands } = document
  if (!isRecord(binding) || typeof binding['binding_revision'] !== 'string') return null
  if (typeof state !== 'string' || !STATES.includes(state)) return null
  if (!Array.isArray(commands)) return null
  const kept: TerminalCommand[] = []
  for (const entry of commands as readonly unknown[]) {
    const command = commandOf(entry)
    if (command === null || kept.some((each) => each.name === command.name)) return null
    kept.push(command)
  }
  // Only the state that lists holds commands.
  if (state !== 'listed' && kept.length > 0) return null
  return { state: state as TerminalCommandsState, commands: kept, revision: binding['binding_revision'] }
}

/** The text of a command as the page draws it: the marker, then the name. */
export function commandText(name: string): string {
  return `${COMMAND_MARKER}${name}`
}
