/**
 * Where each detached draft's conversation stands, read from the host while it is in contact.
 *
 * The rebind decides its three outcomes by comparing what a draft was written for with what the
 * host reports now, so what is reported has to be a fact. A session the host does not know is gone.
 * A session that is there reports the conversation its agent is in. A read that failed reports
 * nothing at all, and a draft nothing was reported for stays exactly as it was: failing to ask is
 * not the same as being told the session ended or the conversation moved.
 */

import type { HostPort } from '../../host/port'
import { failureCode } from '../../host/port'
import type { Draft, DraftTarget } from '../../model/drafts'
import { liveInstance, subjectOf } from '../../model/agent'
import type { SessionAnswers } from '../../model/session-answers'
import type { ObservedTarget } from './lifecycle'

/** The code the host answers a read of a session it does not hold with. */
const UNKNOWN_SESSION = 'UNKNOWN_SESSION'

/** The attachment that presents a draft in its session again: the connection's, one per session. */
export function attachmentFor(sessionId: string): string {
  return `att-${sessionId}`
}

/** The sessions that have a detached draft, once each. */
export function detachedSessions(drafts: readonly Draft[]): readonly string[] {
  const detached = drafts.filter((draft) => draft.state === 'detached')
  return [...new Set(detached.map((draft) => draft.target.sessionId))]
}

/**
 * What a read of one session found: its conversation now, null when the host does not know it or
 * holds it only as closed, and 'unchanged' when it is there with no agent to compare.
 */
export type Standing = DraftTarget | null | 'unchanged'

/**
 * The rebind each detached draft of a session is offered for what the host reported of it.
 *
 * Only a draft that is detached when this is asked is offered one: a bound draft has lost nothing,
 * and a conflicted or an orphaned one is the person's to settle, so an answer that comes after
 * another has decided the same draft changes nothing about it.
 */
export function targetsOf(
  drafts: readonly Draft[],
  sessionId: string,
  stands: Standing
): readonly ObservedTarget[] {
  const observed: ObservedTarget[] = []
  for (const draft of drafts) {
    if (draft.state !== 'detached' || draft.target.sessionId !== sessionId) continue
    observed.push({
      draftId: draft.draftId,
      // A session with no agent running contradicts nothing a draft was written for.
      target: stands === 'unchanged' ? draft.target : stands,
      attachmentId: attachmentFor(sessionId)
    })
  }
  return observed
}

/**
 * Where one session stands, as up to three reads of the host say.
 *
 * `wanted` says whether anyone still waits for the answer, and is asked before each read after the
 * first: a page that was hidden or closed since starts no further call for an answer it will not
 * use. An observation that was given up, or whose read failed for any reason but the host not
 * knowing the session, reports undefined, and the drafts of that session stay as they were.
 *
 * What the first read answers is posted to `answers`, where the bar of the session on screen takes
 * it instead of reading the session again. This never reads from there.
 */
export async function observeSession(
  port: HostPort,
  sessionId: string,
  wanted: () => boolean,
  answers: SessionAnswers
): Promise<Standing | undefined> {
  try {
    const receive = answers.begin(sessionId)
    const read = await port.sessionRead({ session_id: sessionId })
    const active = wanted()
    if (active) receive?.(read.session)
    // A host keeps the record of a session that closed and answers a read of it with that record.
    // Its worker has stopped, so nothing is left to ask about the agents: the session has gone.
    if (read.session.state === 'closed') return null
    if (!active) return undefined
  } catch (failure) {
    return failureCode(failure) === UNKNOWN_SESSION ? null : undefined
  }
  try {
    const agents = await port.sessionAgents(sessionId)
    const live = liveInstance(agents.instances.instances)
    if (live === null) return 'unchanged'
    if (!wanted()) return undefined
    const facts = await port.agentCapabilities({
      subject: subjectOf(sessionId, live.application_instance_id)
    })
    return {
      sessionId,
      applicationInstanceId: live.application_instance_id,
      agentBindingRevision: facts.binding.binding_revision
    }
  } catch {
    return undefined
  }
}
