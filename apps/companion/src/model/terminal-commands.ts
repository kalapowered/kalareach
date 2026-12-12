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

const encoder = new TextEncoder()
const MAX_SUMMARY = 1000
const MAX_LIST_BYTES = 65536
const MAX_REVISION = '18446744073709551615'

// Match the SDK's Summary exclusions and reject unpaired UTF-16 surrogates.
const NOT_IN_A_SUMMARY = /[\p{Cc}\p{Cs}\u00ad\u061c\u200b-\u200f\u2028-\u202e\u2060-\u2064\u2066-\u206f\ufeff\ufff9-\ufffb]/u

function hasFields(value: unknown, fields: readonly string[]): value is Record<string, unknown> {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) return false
  return fields.every((field) => Object.hasOwn(value, field)) && Object.keys(value).length === fields.length
}

function nullableId(value: unknown): boolean {
  return value === null || (
    typeof value === 'string' && value.length > 0 && value.length <= 256 &&
    !/[\p{Cc}\p{Cs}]/u.test(value) && encoder.encode(value).length <= 256
  )
}

function revisionOf(binding: unknown): string | null {
  if (!hasFields(binding, [
    'binding_revision', 'thread_id', 'turn_id', 'profile_id', 'mode', 'rich_mutations_suspended', 'suspension_reason'
  ])) return null
  const { binding_revision: revision, thread_id, turn_id, profile_id, mode, rich_mutations_suspended, suspension_reason } = binding
  if (typeof revision !== 'string' || !/^(0|[1-9][0-9]{0,19})$/.test(revision)) return null
  if (revision.length === MAX_REVISION.length && revision > MAX_REVISION) return null
  if (!nullableId(thread_id) || !nullableId(turn_id) || !nullableId(profile_id)) return null
  if (mode !== 'native_bridge' && mode !== 'gateway' && mode !== 'native_terminal') return null
  if (typeof rich_mutations_suspended !== 'boolean') return null
  if (suspension_reason !== null && typeof suspension_reason !== 'string') return null
  return revision
}

function commandOf(entry: unknown): TerminalCommand | null {
  if (!hasFields(entry, ['name', 'summary'])) return null
  const { name, summary } = entry
  if (typeof name !== 'string' || typeof summary !== 'string') return null
  if (name.length === 0 || name.length > 64 || /[^!-~]/u.test(name)) return null
  if (name.includes(COMMAND_MARKER) || name.includes('$')) return null
  // Bound the UTF-16 input before counting Unicode scalar values.
  if (summary.length === 0 || summary.length > 2 * MAX_SUMMARY) return null
  if (NOT_IN_A_SUMMARY.test(summary) || Array.from(summary).length > MAX_SUMMARY) return null
  return { name, summary }
}

/** Reads one answer of the host, or gives null where the document is outside the shape. */
export function readTerminalCommands(document: unknown): TerminalCommandsReading | null {
  if (!hasFields(document, ['binding', 'state', 'commands'])) return null
  const { binding, state, commands } = document
  const revision = revisionOf(binding)
  if (revision === null || typeof state !== 'string' || !STATES.includes(state)) return null
  if (!Array.isArray(commands) || commands.length > 64) return null
  if ((state === 'listed') !== (commands.length > 0)) return null
  const kept: TerminalCommand[] = []
  const names = new Set<string>()
  for (const entry of commands as readonly unknown[]) {
    const command = commandOf(entry)
    if (command === null || names.has(command.name)) return null
    names.add(command.name)
    kept.push(command)
  }
  // The SDK counts compact JSON, including escapes. Encode only the bounded, checked copy.
  if (encoder.encode(JSON.stringify(kept)).length > MAX_LIST_BYTES) return null
  return { state: state as TerminalCommandsState, commands: kept, revision }
}

/** The text of a command as the page draws it: the marker, then the name. */
export function commandText(name: string): string {
  return `${COMMAND_MARKER}${name}`
}
