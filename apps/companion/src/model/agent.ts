/**
 * A session's agent, as its worker describes it: which instance is live, what it can do now, and
 * what is waiting on a person.
 *
 * Section 12 binds everything to the exact instance, never to "the agent": a read names the
 * instance, and a mutation names the instance and the binding revision it was prepared against, so
 * an answer about a conversation that has since moved is refused rather than applied to the new
 * one. Section 23 gives each action its own capability, and a composer offers an action only where
 * the capability the host checks for it is usable now: an action the host would refuse is not one
 * to put under a person's finger.
 */

import type {
  AgentBindingState,
  AgentCommand,
  AgentInstanceSummary,
  AgentMutationTarget,
  AgentSnapshotEntry,
  AgentSnapshotResult,
  AgentSubject,
  InstanceCapabilityRecord,
  PendingResource,
  PluginActionInvokeParams
} from '@kalareach/protocol'

import type { Control } from './controls'
import { NO_RIGHT_TO_SEND } from './transfer-words'

/** One entry of an instance's semantic history, as the conversation holds it. */
export interface AgentEntry {
  /** Stable across every read: the instance and the entry's own number in its history. */
  readonly id: string
  /**
   * How much of the entry's text this copy carries. A copy carrying more replaces one carrying
   * less, and an identical copy changes nothing.
   */
  readonly revision: string
  readonly instance: string
  readonly entry: AgentSnapshotEntry
}

/**
 * The instance a session's composer speaks to: of the instances that have not ended, the one
 * started last. A session with none has no agent to speak to.
 */
export function liveInstance(
  instances: readonly AgentInstanceSummary[]
): AgentInstanceSummary | null {
  let newest: AgentInstanceSummary | null = null
  for (const instance of instances) {
    if (instance.ended_at !== null) continue
    if (newest === null || BigInt(instance.started_at) >= BigInt(newest.started_at)) {
      newest = instance
    }
  }
  return newest
}

/** What every agent call about `instance` names. */
export function subjectOf(sessionId: string, instance: string): AgentSubject {
  return { session_id: sessionId, application_instance_id: instance }
}

/** What an agent mutation acts on: the instance at the binding revision the person saw. */
export function targetOf(
  sessionId: string,
  instance: string,
  binding: AgentBindingState
): AgentMutationTarget {
  return { subject: subjectOf(sessionId, instance), binding_revision: binding.binding_revision }
}

/** The arguments of an action that takes none: the empty object, as the host hashes it. */
export const NO_ARGUMENTS = 'e30'

/** What pressing a package's control asks of the host, or why this view cannot ask it. */
export type Invocation =
  | { readonly kind: 'call'; readonly params: PluginActionInvokeParams }
  | { readonly kind: 'cannot'; readonly because: string }

/**
 * The conversation a control was drawn under: the instance, the package that recognised it and the
 * binding revision. A package draws its controls for one conversation, and its document does not
 * say which; the view records it when the node arrives.
 */
export interface DrawnUnder {
  readonly instance: string
  readonly plugin_id: string | null
  readonly revision: string
}

/** The conversation the session's agent is in now, or null while this view has not read it. */
export function drawnUnder(
  instance: AgentInstanceSummary | null,
  binding: AgentBindingState | null
): DrawnUnder | null {
  if (instance === null || binding === null) return null
  return {
    instance: instance.application_instance_id,
    plugin_id: instance.plugin_id,
    revision: binding.binding_revision
  }
}

/**
 * Why nothing that needs a package can be asked of an agent no package is bound to.
 *
 * The host adopts an agent that two or more packages recognise equally well bound to none of them,
 * and says why in the instance's refusal: those are its words to show, as it wrote them. An
 * instance with no package and no refusal was recognised by none.
 */
export function unboundBecause(instance: AgentInstanceSummary): string {
  return instance.refusal === null
    ? 'No package recognised this agent.'
    : `No package is bound to this agent. The host says ${instance.refusal}.`
}

/**
 * A reason the host gave, shown as a sentence.
 *
 * The host words some of its reasons as clauses for its own log, in lower case and with no full
 * stop. Every reason this page shows on its own line goes through here: a first letter that is
 * lower case is raised, and a reason that does not end in a full stop, a question mark or an
 * exclamation mark gets a full stop. A reason that is a sentence already is not changed. A reason
 * that starts with a method name, which is the upstream's and keeps its case, is not raised: a name
 * with punctuation (`thread/x`) is told from a word by it, and a plain one (`ping`) by the host's
 * wording of the one reason that starts with a method, "<method> is not classified".
 */
export function hostSentence(reason: string): string {
  const text = reason.trim()
  if (text === '') return ''
  const first = text.split(/\s/, 1)[0] ?? ''
  const raised =
    /^\p{Ll}+[,;:]?$/u.test(first) && !/^\S+ is not classified\b/.test(text)
      ? text.charAt(0).toUpperCase() + text.slice(1)
      : text
  return /[.!?]$/.test(raised) ? raised : `${raised}.`
}

/** What a suspended binding says when the host gave no reason of its own. */
function suspensionOf(binding: AgentBindingState): string {
  return hostSentence(
    binding.suspension_reason ??
      'The host could not confirm which conversation this agent is in, so nothing is sent to it from here. The terminal still works.'
  )
}

/**
 * Builds the call a control makes, from what this view has read of the session's agent.
 *
 * The call names the package that recognised the agent, the control's registered action, and the
 * instance at the binding revision the person saw. A control is called only under the conversation
 * it was drawn under: after the agent moved, the revision this view holds now is not the one the
 * control was drawn for, and sending it would hide the move from the host. A control drawn before
 * this view had read the agent has no conversation to be called under until it is drawn again.
 *
 * Only a control that declares no parameters, on a surface that collects none, is called: this view
 * has no way yet to collect an argument, and sending an action what it needs would be the host's
 * refusal after a press the person had no way to complete. An action that answers a pending
 * request names the request, which a control does not, and the host refuses it for that.
 *
 * `input` is the reason the surface around the control takes something the call does not carry, a
 * form's fields for one, or null when it takes nothing.
 */
export function invocationOf(
  control: Control,
  sessionId: string,
  instance: AgentInstanceSummary | null,
  binding: AgentBindingState | null,
  drawn: DrawnUnder | null,
  input: string | null
): Invocation {
  const now = drawnUnder(instance, binding)
  if (instance === null || binding === null || now === null) {
    return { kind: 'cannot', because: 'This view has no agent it can call.' }
  }
  if (drawn === null) {
    return {
      kind: 'cannot',
      because: 'This was shown before the agent was read. It works when the package draws it again.'
    }
  }
  if (
    drawn.instance !== now.instance ||
    drawn.plugin_id !== now.plugin_id ||
    drawn.revision !== now.revision
  ) {
    return {
      kind: 'cannot',
      because: 'The conversation moved since this was shown. It works when the package draws it again.'
    }
  }
  if (instance.plugin_id === null) {
    return { kind: 'cannot', because: unboundBecause(instance) }
  }
  if (input !== null) {
    return { kind: 'cannot', because: input }
  }
  if (control.parameters === undefined) {
    return { kind: 'cannot', because: 'This view cannot tell what this action takes.' }
  }
  if (control.parameters.parameters.length > 0) {
    return { kind: 'cannot', because: 'This action asks for input this view cannot take yet.' }
  }
  return {
    kind: 'call',
    params: {
      target: targetOf(sessionId, instance.application_instance_id, binding),
      plugin_id: instance.plugin_id,
      action: control.action_id,
      draft_id: null,
      resource_id: null,
      parameters: NO_ARGUMENTS
    }
  }
}

/** One entry of `instance`'s history, as the conversation holds it. */
export function agentEntry(instance: string, entry: AgentSnapshotEntry): AgentEntry {
  return {
    id: `${instance}:${entry.node}`,
    revision: String(new TextEncoder().encode(entry.text).length),
    instance,
    entry
  }
}

/** How many of one instance's entries this device's history filter withheld, as its reads said. */
export interface WithheldCount {
  /** Withheld in ranges already counted apart, which no later read covers again. */
  readonly settled: number
  /** The newest read of the history's open end: where it started, and how many it withheld. */
  readonly tail: { readonly from: string | null; readonly count: number } | null
}

/**
 * Folds one read's parts, the first of which started at `from`, into an instance's count.
 *
 * Each part counts what it withheld in the range it covered. A part that stopped at a limit covers
 * a closed range, which ends where the next part begins. A part that did not covers everything from
 * where it started, so its count includes whatever later parts count too: what it withheld on its
 * own is its count less theirs. That is why a read that found entries reads on from after the last
 * one, and why the next read, which starts at the same place as the last part or later, takes the
 * last part's count over. Whatever order the filter withholds entries in, nothing is counted twice.
 * An entry withheld after a read counted the range it falls in can be left out, so the total is a
 * lower bound, and a view says "at least".
 */
export function foldWithheld(
  count: WithheldCount | undefined,
  from: string | null,
  parts: readonly AgentSnapshotResult[]
): WithheldCount {
  if (parts.length === 0) return count ?? { settled: 0, tail: null }
  // The ranges read, in order: the previous open-ended read when this one starts later than it
  // did, then this read's parts. A previous read that started where this one does is read again.
  const previous = count?.tail ?? null
  const ranges: { readonly withheld: number; readonly closed: boolean }[] = []
  if (previous !== null && previous.from !== from) {
    ranges.push({ withheld: previous.count, closed: false })
  }
  let start = from
  let lastStart = from
  for (const part of parts) {
    lastStart = start
    ranges.push({ withheld: Number(part.withheld_entries), closed: part.continuation !== null })
    const last = part.entries.at(-1)
    start =
      part.continuation?.from_node ?? (last === undefined ? start : String(BigInt(last.node) + 1n))
  }
  // From the last range back: a closed range's count is its own, and an open one's is its count
  // less everything after it.
  const own = new Array<number>(ranges.length).fill(0)
  let after = 0
  for (let index = ranges.length - 1; index >= 0; index -= 1) {
    const range = ranges[index]
    if (range === undefined) continue
    own[index] = range.closed ? range.withheld : Math.max(0, range.withheld - after)
    after += own[index] ?? 0
  }
  const openEnded = parts.at(-1)?.continuation === null
  const settledNow = own.slice(0, openEnded ? -1 : undefined).reduce((total, each) => total + each, 0)
  return {
    settled: (count?.settled ?? 0) + settledNow,
    tail: openEnded ? { from: lastStart, count: own.at(-1) ?? 0 } : null
  }
}

/** How many entries of every instance read so far the host withheld from this device. */
export function withheldTotal(counts: ReadonlyMap<string, WithheldCount>): number {
  let total = 0
  for (const count of counts.values()) total += count.settled + (count.tail?.count ?? 0)
  return total
}

/** The capability each record is about, and the record. */
export function capabilityRecords(
  records: readonly InstanceCapabilityRecord[]
): ReadonlyMap<string, InstanceCapabilityRecord> {
  return new Map(records.map((record) => [record.capability_id, record]))
}

/**
 * The capability the host checks for each composer action, as section 23's registry and the
 * broker's admission name them.
 */
export const COMPOSER_CAPABILITIES = {
  submit: 'agent.prompt',
  queue: 'agent.prompt.queue',
  steer: 'agent.steer',
  interrupt: 'agent.cancel',
  answer: 'agent.approval'
} as const

/** The composer's own actions, which the specification names. */
export type ComposerAction = Exclude<keyof typeof COMPOSER_CAPABILITIES, 'answer'>

/** The right each composer action needs, as section 23 maps methods to rights. */
const COMPOSER_RIGHTS: Readonly<Record<keyof typeof COMPOSER_CAPABILITIES, readonly string[]>> = {
  submit: ['agent.prompt'],
  queue: ['agent.prompt'],
  steer: ['agent.prompt'],
  interrupt: ['agent.cancel'],
  answer: ['agent.approval.respond']
}

/** Whether one action is offered now, and why not when it is not. */
export interface Offer {
  readonly offered: boolean
  /** Why not, in the host's words where it gave any. Null when the action is offered. */
  readonly reason: string | null
}

/** The instance the composer speaks to, as the session's instances list it, or null. */
export function composerInstance(
  instances: readonly AgentInstanceSummary[] | null,
  id: string | null
): AgentInstanceSummary | null {
  return instances?.find((each) => each.application_instance_id === id) ?? null
}

/** What the composer offers for the live instance. */
export type ComposerOffers = Readonly<Record<keyof typeof COMPOSER_CAPABILITIES, Offer>>

/** What decides the offers. */
export interface ComposerFacts {
  /** Whether the session's agent has been read at all. */
  readonly known: boolean
  /**
   * The live instance the composer speaks to, or null where none was read or none is live. The
   * voice route and the approvals view pass null for a live instance too: the host gives a binding
   * for any instance it holds, so a binding does not show that a package is bound, but each view
   * stops short of the offer for an agent no package took (the voice route at an agent on no turn,
   * the approvals view at a request that needs a package's decoder).
   */
  readonly instance: AgentInstanceSummary | null
  /** The binding in force, or null before one has been read or when no agent is live. */
  readonly binding: AgentBindingState | null
  /** The instance's capability records, or null before they have been read. */
  readonly capabilities: ReadonlyMap<string, InstanceCapabilityRecord> | null
  /** The rights this device holds, or null while it has not been told. */
  readonly rights: ReadonlySet<string> | null
  /**
   * Whether the host's own signals say that an agent is in the session, busy or waiting. A view that
   * has not read them passes nothing, and where no binding stands that says no agent is known.
   */
  readonly signalled?: boolean
}

const OFFERED: Offer = { offered: true, reason: null }

/** Why nothing is offered for an agent that the host knows from its signals and that no conversation is read from. */
export const SIGNALLED_NOT_REACHED = 'Messages from the phone do not reach this agent. Use the Terminal tab.'

/**
 * What the composer offers, action by action.
 *
 * An action is offered only when its capability is usable now, this device holds the right it
 * needs, and the binding is one the host has verified. An instance that no package is bound to
 * offers nothing, and says why in the host's words. Steering and interrupting also need a turn to
 * be running, since each names that turn. A fact nobody has told this device is not a fact it
 * guesses: until the capability records are read and the connection has said what it may do,
 * nothing is offered.
 */
export function composerOffers({
  known,
  instance,
  binding,
  capabilities,
  rights,
  signalled = false
}: ComposerFacts): ComposerOffers {
  const offer = (action: keyof typeof COMPOSER_CAPABILITIES): Offer => {
    if (!known) return { offered: false, reason: 'Reading this session’s agent…' }
    if (instance !== null && instance.plugin_id === null) {
      return { offered: false, reason: unboundBecause(instance) }
    }
    if (binding === null) {
      return { offered: false, reason: signalled ? SIGNALLED_NOT_REACHED : 'No agent is running in this session.' }
    }
    if (binding.rich_mutations_suspended) {
      return { offered: false, reason: suspensionOf(binding) }
    }
    if ((action === 'steer' || action === 'interrupt') && binding.turn_id === null) {
      return { offered: false, reason: 'The agent is not running a turn.' }
    }
    const record = capabilities?.get(COMPOSER_CAPABILITIES[action])
    if (record === undefined) {
      return { offered: false, reason: 'This agent has not said it can do this.' }
    }
    if (record.state !== 'qualified_available') {
      return {
        offered: false,
        reason: hostSentence(record.disabled_reason ?? 'This agent cannot do this right now.')
      }
    }
    if (rights === null) {
      return { offered: false, reason: 'This device does not know yet what it may do here.' }
    }
    if (COMPOSER_RIGHTS[action].some((right) => !rights.has(right))) {
      return { offered: false, reason: 'This device was not granted this.' }
    }
    return OFFERED
  }
  return {
    submit: offer('submit'),
    queue: offer('queue'),
    steer: offer('steer'),
    interrupt: offer('interrupt'),
    answer: offer('answer')
  }
}

/**
 * The commands a draft that starts with a slash asks for: those the agent advertises whose name
 * starts with what follows the slash, in the agent's order. A draft that does not start with a
 * slash asks for none.
 */
export function slashCommandsFor(
  commands: readonly AgentCommand[],
  draftText: string
): readonly AgentCommand[] {
  if (!draftText.startsWith('/')) return []
  const typed = draftText.slice(1).toLowerCase()
  return commands.filter((command) => command.name.toLowerCase().startsWith(typed))
}

/** What decides whether a file is offered. */
export interface AttachFacts {
  /** Whether there is a live connection. */
  readonly connected: boolean
  /** Whether the host is one this device is paired with, not the one on this computer. */
  readonly paired: boolean
  /** The rights the connection holds, or null while they are not known. */
  readonly rights: ReadonlySet<string> | null
}

/**
 * Whether a file may be sent for a draft, and why not when it may not.
 *
 * A file goes to the host on this computer and is given a path there, which the person types into
 * the agent's terminal themselves. So it needs a connection to that host and the two rights an
 * upload and a prompt need, and nothing of the agent: no agent says it takes attachments, and none
 * is asked to. A host this device is paired with takes no file from it.
 */
export function attachOffer({ connected, paired, rights }: AttachFacts): Offer {
  if (!connected) return { offered: false, reason: 'Not in contact with this host.' }
  if (paired) {
    return { offered: false, reason: 'A host this device is paired with takes no file from it.' }
  }
  if (rights === null) {
    return { offered: false, reason: 'This device does not know yet what it may do here.' }
  }
  if (ATTACH_RIGHTS.some((right) => !rights.has(right))) {
    return { offered: false, reason: 'This device was not granted this.' }
  }
  return OFFERED
}

/**
 * Whether a file may be sent for a draft from a phone, and why not when it may not.
 *
 * Over a host the phone is paired with the file goes to the application, which sends it in chunks and
 * keeps it across a lost connection and a restart. It needs the connection and the two rights, as
 * a file for a host on this computer does; without a right the words say whom to ask.
 */
export function phoneAttachOffer({ connected, paired, rights }: AttachFacts): Offer {
  if (!paired) return attachOffer({ connected, paired, rights })
  if (!connected) return { offered: false, reason: 'Not in contact with this host.' }
  if (rights === null) return { offered: false, reason: 'This device does not know yet what it may do here.' }
  if (ATTACH_RIGHTS.some((right) => !rights.has(right))) {
    return { offered: false, reason: NO_RIGHT_TO_SEND }
  }
  return OFFERED
}

/** The rights a file needs: an upload to the host, and the prompt it is for. */
const ATTACH_RIGHTS: readonly string[] = ['files.upload', 'agent.prompt']

/**
 * The packages whose instances take approvals and messages over a channel that confirms nothing.
 *
 * A presentation policy, not a host fact and not an authority check: it decides which words and
 * which line the page shows for an outcome the host's own word left unknown, and nothing the host
 * admits is decided by it.
 */
export const CHANNEL_PACKAGES: readonly string[] = ['kalareach/claude-code']

/** Whether `pluginId` is a package of [`CHANNEL_PACKAGES`]. */
export function isChannelPackage(pluginId: string | null): boolean {
  return pluginId !== null && CHANNEL_PACKAGES.includes(pluginId)
}

/**
 * How a request is named to a person: the identifier its agent sent it under, without the quotes
 * of the JSON form a string identifier keeps.
 */
export function requestLabel(resource: PendingResource): string {
  const upstream = resource.request.upstream
  try {
    const read: unknown = JSON.parse(upstream)
    if (typeof read === 'string' || typeof read === 'number') return String(read)
  } catch {
    // Not JSON: the identifier is shown as it came.
  }
  return upstream
}

/** What the notice about approvals says, and what it offers beside the sentence. */
export interface ApprovalNotice {
  /** Why approvals are not answered here, in the record's own words where it gave some. */
  readonly sentence: string
  /** The way to the terminal: offered, or why it is not. */
  readonly terminal: 'offer' | 'no_input' | 'not_connected'
}

/** The sentence for a capability record that is present and says nothing of its own. */
const APPROVAL_STATE_SENTENCES: Readonly<
  Record<Exclude<InstanceCapabilityRecord['state'], 'qualified_available'>, string>
> = {
  version_qualified:
    'This version of Claude Code was qualified, but nothing has shown that this host can use Channels with it.',
  missing_installation: 'Claude Code’s Channels connection is not installed.',
  permission_required:
    'An operating-system permission is needed before approvals can be answered from here.',
  incompatible: 'The installed Claude Code cannot relay approvals to this host.',
  temporarily_unavailable: 'Channels is not available at the moment.',
  not_tested: 'Nothing has shown yet whether approvals can be answered from here.'
}

/** What the notice says when the instance has no record for answering approvals at all. */
const NO_APPROVAL_RECORD =
  'This device cannot answer Claude Code’s approvals. Channels has not shown that it is on for this session.'

/**
 * What the notice says when a request is pending that nothing has read, and nothing else keeps the
 * terminal's notice up.
 */
const UNREAD_REQUEST =
  'Claude Code is waiting on a request that this host could not read, so it cannot be answered from here.'

/**
 * Whether `instance` has a request pending that no decoder has read into an approval.
 *
 * The host reads a request a channel relays as it arrives, and again when a recovery ends. One it
 * could not read (its source no longer held, or no package that may decode it) stays pending and is
 * not an approval a person can answer here, so only the terminal can answer it.
 */
export function hasUnreadRequest(
  resources: readonly PendingResource[],
  instance: string | null
): boolean {
  return (
    instance !== null &&
    resources.some(
      (resource) =>
        resource.kind !== 'upstream_action' &&
        resource.state === 'pending' &&
        !resource.interpretation_verified &&
        resource.application_instance_id === instance
    )
  )
}

/**
 * The notice a session shows when its agent asks for approvals in its terminal, or null when there
 * is nothing to say.
 *
 * It says nothing before the records are read, before a live connection has said what it may do,
 * for an agent whose package is not in [`CHANNEL_PACKAGES`], and while the approval capability is
 * usable and the binding's rich mutations are not suspended, unless `unread` says a request is
 * pending that nothing has read. A record that is present and not usable gives its own reason, with
 * one sentence per state where it gave none, and an absent record gives the instance's own refusal
 * where it has one: those come first, because they stay true when a suspension ends. Otherwise a
 * suspended binding gives the host's reason for it, the one the decisions show, and an absent
 * record with no refusal says that Channels has not shown it is on. Last, a request nothing has
 * read says so. Each reason is shown as a sentence ([`hostSentence`]). The terminal is offered only
 * with a live connection and the right to type in it.
 */
export function approvalNoticeFor({
  instance,
  capabilities,
  binding,
  unread,
  connected,
  rights
}: {
  readonly instance: AgentInstanceSummary | null
  readonly capabilities: ReadonlyMap<string, InstanceCapabilityRecord> | null
  readonly binding: AgentBindingState | null
  /** Whether a request of this instance is pending that nothing has read ([`hasUnreadRequest`]). */
  readonly unread: boolean
  readonly connected: boolean
  readonly rights: ReadonlySet<string> | null
}): ApprovalNotice | null {
  if (instance === null || capabilities === null) return null
  if (!isChannelPackage(instance.plugin_id)) return null
  // A connection that has not said what it may do is not told it may not type.
  if (connected && rights === null) return null
  const record = capabilities.get(COMPOSER_CAPABILITIES.answer)
  // What the instance's own records say about answering approvals here comes first: a suspension
  // that ends does not change it, so it is the reason that is still true when the host recovers.
  let own: string | null = null
  if (record === undefined) {
    if (typeof instance.refusal === 'string') own = hostSentence(instance.refusal)
  } else if (record.state !== 'qualified_available') {
    own = hostSentence(record.disabled_reason ?? APPROVAL_STATE_SENTENCES[record.state])
  }
  let sentence: string
  if (own !== null) {
    sentence = own
  } else if (binding?.rich_mutations_suspended === true) {
    // The host holds rich mutations back, and the buttons give the same reason.
    sentence = suspensionOf(binding)
  } else if (record === undefined) {
    sentence = hostSentence(NO_APPROVAL_RECORD)
  } else if (unread) {
    sentence = UNREAD_REQUEST
  } else {
    return null
  }
  const terminal = !connected
    ? 'not_connected'
    : rights?.has('terminal.input') === true
      ? 'offer'
      : 'no_input'
  return { sentence, terminal }
}

/**
 * The requests a person can answer now: approvals whose interpretation a granted decoder verified
 * and that are still pending. Section 11: an opaque request is not an actionable approval until
 * then.
 */
export function actionableApprovals(
  resources: readonly PendingResource[],
  instance: string | null = null
): readonly PendingResource[] {
  return resources.filter(
    (resource) =>
      resource.kind === 'approval' &&
      resource.interpretation_verified &&
      resource.state === 'pending' &&
      (instance === null || resource.application_instance_id === instance)
  )
}

/**
 * The binding's state, as a control's visibility predicate names it, or null while it is not known.
 *
 * A binding whose rich mutations are suspended is one the host holds back, for a native selection
 * it could not observe or because its record store has a fault, so its state is unknown here
 * rather than any of the named ones: a control that turns on it stays hidden.
 */
export function bindingStateOf(
  binding: AgentBindingState | null,
  waitingOnPerson: boolean
): 'bound' | 'upstream_busy' | 'awaiting_person' | null {
  if (binding === null || binding.rich_mutations_suspended) return null
  if (waitingOnPerson) return 'awaiting_person'
  if (binding.turn_id !== null) return 'upstream_busy'
  return 'bound'
}
