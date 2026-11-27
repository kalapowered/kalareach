import type { HostLabel } from '../host/port'

/**
 * The words the top bar says while a connection is live, for the host it is to.
 *
 * `paired` is the fact about the live connection: a host this device is paired with, or the host on
 * this computer. The host in use only supplies the name, and only when the connection is to a
 * paired host. The state comes first and the name after it, so a name that wraps or runs long never
 * moves the state out of the first line. A name that is blank says nothing, so a paired host that
 * has none, and a paired connection whose host the state does not name, read as the host the person
 * chose. An organisation's host is a paired host and reads as one.
 */
export function inContactWords(paired: boolean, host: HostLabel | null): string {
  if (!paired) return 'Connected to this machine'
  const name = host?.kind === 'paired' ? host.name.trim() : ''
  return name === '' ? 'Connected to the host you chose' : `Connected to ${name}`
}
