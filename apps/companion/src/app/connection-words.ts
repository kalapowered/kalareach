import type { HostLabel } from '../host/port'
import { nameWords } from '../model/sharing'

/** What native code calls a host that gave it no name this computer could read. */
const UNNAMED_HOST = 'your host'

/**
 * The words the top bar says while a connection is live, for the host it is to.
 *
 * `paired` is the fact about the live connection: a host this device is paired with, or the host on
 * this computer. The host in use only supplies the name, and only when the connection is to a
 * paired host. The state comes first and the name after it, so a name that wraps or runs long never
 * moves the state out of the first line.
 *
 * The name is another machine's text inside a sentence about which machine this is, so it goes
 * through the page's rule for a name that someone typed: a character that hides or turns text round
 * shows as a visible mark, and a name cannot read as the interface's own words. A name that is blank
 * says nothing, so a paired host that has none, and a paired connection whose host the state does
 * not name, read as native code names a host that gave no name. An organisation's host is a paired
 * host and reads as one.
 */
export function inContactWords(paired: boolean, host: HostLabel | null): string {
  if (!paired) return 'Connected to this machine'
  const name = host?.kind === 'paired' ? nameWords(host.name).trim() : ''
  return `Connected to ${name === '' ? UNNAMED_HOST : name}`
}
