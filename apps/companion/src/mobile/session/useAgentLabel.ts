/**
 * The name that the page shows for a bound agent: the label of the control that starts that agent.
 *
 * The launch surface gives each agent that the host can start a label, and the start control says it
 * (`chipName`). A rejected read can try again. A successful answer settles the label, including
 * the absence of an offer. There is one source of the name; a session whose surface does not name the agent
 * has no name, and the page says `Commands` without one.
 */

import { useEffect, useMemo, useState } from 'react'

import { AGENT_READ_CADENCE_MS } from '../../app/agent'
import { readOnCadence } from '../../app/cadence'
import type { DraftTarget } from '../../model/drafts'
import type { HostPort } from '../../host/port'

/** The package name confirmed for this live instance and conversation. */
export function useAgentLabel(
  port: HostPort,
  target: DraftTarget | null,
  opening: string | undefined,
  pluginId: string | null,
  wanted: boolean
): string | null {
  // Another admission can change the offer under the same package ID. Ordinary polls keep the key.
  const sessionId = target?.sessionId
  const instance = target?.applicationInstanceId
  const revision = target?.agentBindingRevision
  const request = useMemo(
    () => wanted && opening !== undefined && pluginId !== null && sessionId && instance && revision
      ? { port, sessionId, opening, pluginId, instance, revision } : null,
    [port, sessionId, opening, pluginId, instance, revision, wanted]
  )
  const [found, setFound] = useState<{
    readonly request: NonNullable<typeof request>
    readonly label: string | null
  } | null>(null)
  useEffect(() => {
    if (request === null) return
    const { port, sessionId, opening, pluginId } = request
    let current = true
    const reads = readOnCadence(async () => {
      const reading = await port.launchSurface({ session_id: sessionId }, opening)
      if (!current) return
      reads.stop()
      const offer = reading.state === 'served' ? reading.surface.offers.find((each) => each.plugin_id === pluginId) : undefined
      setFound({ request, label: offer?.label ?? null })
    }, AGENT_READ_CADENCE_MS)
    reads.now()
    return () => {
      current = false
      reads.stop()
    }
  }, [request])
  return found?.request === request ? found.label : null
}
