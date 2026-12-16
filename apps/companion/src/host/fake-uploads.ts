/**
 * What the scripted host does with the files a phone sends it as a paired device.
 *
 * The application owns an upload between calls, so the scripted host does too: an upload the page
 * starts stays open, and listed by `uploadsOpen`, until a test moves it on (`progress`, `pause`,
 * `resume`, `finish`, `refuse`) or the page cancels it. A test also says what the application left
 * from an earlier run (`leave`), what the next bind or the next cancel answers, and reads what the
 * page asked: the files started, the cancels, the binds, the texts set and the drafts ended. The
 * draft is the device's own, one for each session, as the application keeps it.
 */

import type {
  AttachmentHandle,
  DraftReview,
  HandedFile,
  OpenUpload,
  PairedBound,
  PairedText,
  PromptDraft,
  Settled,
  ShownDraft,
  UploadCancelled
} from './port'
import { handedLength } from './port'
import { CHANGED_BEFORE_REMOVE, NO_DRAFT, REMOVE_FIRST } from '../model/transfer-words'

/** What a failure carries across the boundary: data, not an `Error`. */
export interface ScriptedFailure {
  readonly code: string
  readonly message: string
}

/** A file the page started. */
export interface StartedUpload {
  readonly key: string
  readonly name: string
  readonly byteLen: number
  readonly sessionId: string | null
}

// A plain host keeps uploads for the device. An organisation keeps them for the sign-in.
type Owner = string | null | undefined

interface Live {
  readonly owner: Owner
  readonly key: string
  readonly name: string
  readonly byteLen: number
  readonly sessionId: string | null
  readonly handle: AttachmentHandle
  state: 'sending' | 'paused' | 'cancelAsked'
  stage: NonNullable<OpenUpload['stage']>
  done: number
  of: number
  readonly resolve: (handle: AttachmentHandle) => void
  readonly reject: (failure: ScriptedFailure) => void
}

// Only the identity of the original request survives verified delivery.
interface Delivery {
  readonly draftId: string
  readonly actionId: string
  readonly method: string
}

interface Retired extends Delivery {
  readonly retired: true
}

interface Submitted extends Delivery {
  readonly localId: string | null
  readonly revision: number
  readonly files: string[]
}

interface Release {
  readonly actionId: string
  readonly opening: number
  readonly revision: number
  readonly files: readonly Pick<AttachmentHandle, 'transfer_id' | 'original_file_name' | 'byte_len'>[]
  readonly reviewed: boolean
}

interface HostDraft {
  readonly draftId: string
  revision: number
  text: string
  readonly attachments: { readonly handle: Pick<AttachmentHandle, 'transfer_id'> }[]
}

/** The members the application's bind takes. */
const BIND_MEMBERS: ReadonlySet<string> = new Set(['session_id', 'text', 'transfer_id', 'contribution'])

/** What the application says to a call whose upload was cancelled. */
const CANCELLED_WORDS = 'this file was cancelled before it was sent in full'

export class FakeUploads {
  readonly started: StartedUpload[] = []
  readonly cancels: string[] = []
  readonly binds: Record<string, unknown>[] = []
  readonly texts: { readonly sessionId: string; readonly text: string }[] = []
  readonly ended: string[] = []
  readonly #live = new Map<string, Live>()
  readonly #submitted = new WeakMap<HostDraft, Submitted>()
  // One phone record per owner and session. The host keeps its own draft reference.
  readonly #byOwner = new Map<Owner, Map<string, HostDraft | Retired>>()
  readonly #recorded = new Set<string>()
  readonly #release = new WeakMap<HostDraft, Release>()
  #nextPrompt: 'refused' | 'interrupted' | 'invalid' | 'channel' | null = null
  #rejected: { owner: Owner; draft: HostDraft } | undefined
  readonly rejectionSteps: string[] = []
  /** The handle of each upload this host published, by transfer: a draft's attachment carries the handle it was bound with. */
  readonly #handles = new Map<string, { readonly owner: Owner; readonly handle: AttachmentHandle }>()
  readonly #make: (file: HandedFile) => AttachmentHandle
  readonly #throw: (failure: ScriptedFailure) => never
  readonly #owner: () => Owner
  readonly #saved = new Map<Owner, OpenUpload[]>()
  #endRefused: ScriptedFailure | null = null
  #refuseNext: ScriptedFailure | null = null
  #bindRefusal: ScriptedFailure | null = null
  #cancelState: UploadCancelled['state'] = 'cancelled'
  #askedSaid: string | null = null
  #cancelFailure: ScriptedFailure | null = null
  #cancelGate: { readonly promise: Promise<void>; readonly release: () => void } | null = null
  #draftCounter = 0

  constructor(make: (file: HandedFile) => AttachmentHandle, fail: (failure: ScriptedFailure) => never, owner: () => Owner) {
    this.#owner = owner
    this.#make = make
    this.#throw = fail
  }

  get #drafts(): Map<string, HostDraft | Retired> {
    const owner = this.#owner()
    let drafts = this.#byOwner.get(owner)
    if (!drafts) {
      drafts = new Map()
      this.#byOwner.set(owner, drafts)
    }
    return drafts
  }

  #active(sessionId: string): HostDraft | undefined {
    const entry = this.#drafts.get(sessionId)
    return entry && !('retired' in entry) ? entry : undefined
  }

  invalidateReviews(sessionId?: string): void {
    for (const entries of this.#byOwner.values()) {
      for (const [session, entry] of entries) {
        if ((sessionId === undefined || sessionId === session) && !('retired' in entry)) this.#release.delete(entry)
      }
    }
  }

  forget(): void {
    for (const drafts of this.#byOwner.values()) drafts.clear()
  }

  #left(owner: Owner): OpenUpload[] {
    let rows = this.#saved.get(owner)
    if (!rows) {
      rows = []
      this.#saved.set(owner, rows)
    }
    return rows
  }

  // What the page asks.

  send(file: HandedFile, sessionId: string | null, key: string): Promise<AttachmentHandle> {
    if (this.#refuseNext !== null) {
      const failure = this.#refuseNext
      this.#refuseNext = null
      this.#throw(failure)
    }
    this.started.push({ key, name: file.name, byteLen: handedLength(file), sessionId })
    const handle = this.#make(file)
    const owner = this.#owner()
    this.#handles.set(handle.transfer_id, { owner, handle })
    return new Promise((resolve, reject) => {
      this.#live.set(key, {
        owner,
        key,
        name: file.name,
        byteLen: handedLength(file),
        sessionId,
        handle,
        state: 'sending',
        stage: 'starting',
        done: 0,
        of: 0,
        resolve,
        reject: (failure) => {
          // eslint-disable-next-line @typescript-eslint/prefer-promise-reject-errors -- a command's failure is data
          reject(failure)
        }
      })
    })
  }

  open(): readonly OpenUpload[] {
    const owner = this.#owner()
    const live = [...this.#live.values()].filter((each) => each.owner === owner).map(
      (each): OpenUpload => ({
        key: each.key,
        state: each.state,
        sessionId: each.sessionId,
        fileName: each.name,
        byteLen: each.byteLen,
        acknowledgedChunks: each.done,
        chunks: each.of,
        stage: each.stage,
        handle: null,
        said: null
      })
    )
    return [...live, ...this.#left(owner)]
  }

  async cancel(key: string): Promise<UploadCancelled> {
    const owner = this.#owner()
    this.cancels.push(key)
    if (this.#cancelGate !== null) await this.#cancelGate.promise
    const entry = this.#live.get(key)
    const live = entry?.owner === owner ? entry : undefined
    const left = this.#left(owner).find((each) => each.key === key)
    if (live === undefined && left === undefined) {
      this.#throw({ code: 'INVALID_ARGUMENT', message: 'no open upload has that key' })
    }
    // The application records a cancel first: whatever fails after it, the upload is cancelled, and
    // it is listed as such until the cancel is finished.
    if (this.#cancelState === 'asked' || this.#cancelFailure !== null) {
      this.#markAsked(key, owner)
      if (this.#cancelFailure !== null) {
        const failure = this.#cancelFailure
        this.#cancelFailure = null
        this.#throw(failure)
      }
      return { key, state: 'asked', releasedByteLen: null, handle: null, said: this.#askedSaid }
    }
    this.#saved.set(owner, this.#left(owner).filter((each) => each.key !== key))
    if (this.#cancelState === 'published') {
      const handle = live?.handle ?? left?.handle ?? null
      if (live !== undefined) {
        this.#live.delete(key)
        live.resolve(live.handle)
      }
      return { key, state: 'published', releasedByteLen: null, handle, said: null }
    }
    if (live !== undefined) {
      this.#live.delete(key)
      live.reject({ code: 'PERMISSION_DENIED', message: CANCELLED_WORDS })
    }
    return {
      key,
      state: this.#cancelState,
      releasedByteLen: this.#cancelState === 'cancelled' ? String(live?.byteLen ?? left?.byteLen ?? 0) : null,
      handle: null,
      said: null
    }
  }

  bind(params: Record<string, unknown>): Settled {
    this.binds.push(params)
    // The application reads a bind's parameters closed: a member it does not name is refused.
    const unknown = Object.keys(params).find((member) => !BIND_MEMBERS.has(member))
    if (unknown !== undefined) {
      this.#throw({
        code: 'INVALID_ARGUMENT',
        message: `those are not this operation's parameters: unknown field \`${unknown}\``
      })
    }
    if (this.#bindRefusal !== null) {
      const failure = this.#bindRefusal
      this.#bindRefusal = null
      this.#throw(failure)
    }
    const transfer = String(params.transfer_id)
    const owner = this.#owner()
    const upload = this.#handles.get(transfer)
    const handle = upload?.handle ?? this.#left(owner).find((row) => row.handle?.transfer_id === transfer)?.handle
    if ((upload && upload.owner !== owner) || (owner !== undefined && !handle)) {
      this.#throw({ code: 'PERMISSION_DENIED', message: 'no upload for this account has that transfer' })
    }
    const sessionId = String(params.session_id)
    const previous = this.kept(sessionId)
    if (previous.made && previous.revision === null) {
      if (previous.attachments.length > 0) this.#throw({ code: 'DRAFT_CONFLICT', message: REMOVE_FIRST })
      this.#drafts.delete(sessionId)
    }
    const draft = this.#active(sessionId) ?? this.#start(sessionId, typeof params.text === 'string' ? params.text : '')
    draft.revision += 1
    // The application's own shape: the attachment carries the handle it was bound with.
    const attachment = { handle: handle ?? { transfer_id: transfer } }
    draft.attachments.push(attachment)
    this.#bound(transfer)
    const value: PairedBound & { readonly attachment: unknown } = {
      draftId: draft.draftId,
      revision: String(draft.revision),
      attachment
    }
    return { receipt: null, action_id: null, value, answer_lost: false }
  }

  /** The draft the device keeps for a session already holds a file: one bound before this window, or by another. */
  keep(sessionId: string, handle: AttachmentHandle): void {
    const draft = this.#active(sessionId) ?? this.#start(sessionId, '')
    draft.attachments.push({ handle })
    this.#bound(handle.transfer_id)
  }

  #bound(transfer: string): void {
    const owner = this.#owner()
    this.#saved.set(owner, this.#left(owner).filter((entry) => entry.handle?.transfer_id !== transfer))
  }

  kept(sessionId: string): { made: boolean; draftId: string | null; revision: string | null; attachments: unknown[]
    discardPending: boolean; discardUnknown: boolean; submittedActionId: string | null; submittedLocalId: string | null } {
    const draft = this.#active(sessionId)
    const submitted = draft && this.#matching(draft)
    return draft === undefined
      ? { made: false, draftId: null, revision: null, attachments: [], discardPending: false, discardUnknown: false, submittedActionId: null, submittedLocalId: null }
      : {
          made: true, draftId: draft.draftId, revision: String(draft.revision), attachments: draft.attachments,
          discardPending: false, discardUnknown: false, submittedActionId: submitted?.actionId ?? null,
          submittedLocalId: submitted?.localId ?? null
        }
  }

  // Native code accepts the phone's UUID and its base-36 fallback for this session only.
  checkLocalId(sessionId: string, localId: string): void {
    const prefix = `local:${sessionId}:`
    const key = localId.slice(prefix.length)
    const uuid = /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/i
    if (!localId.startsWith(prefix) || !(uuid.test(key) || /^[0-9a-z]{1,11}-[0-9a-z]{0,10}$/.test(key))) {
      this.#throw({ code: 'DRAFT_CONFLICT', message: CHANGED_BEFORE_REMOVE })
    }
  }

  checkPrompt(sessionId: string, draftId: string, expected: PromptDraft | undefined): void {
    const draft = this.#active(sessionId)
    if (!draft) this.#throw({ code: 'DRAFT_CONFLICT', message: NO_DRAFT })
    if (
      !expected || draft.draftId !== draftId || draft.draftId !== expected.draftId ||
      draft.attachments.length !== expected.transferIds.length ||
      draft.attachments.some((file, i) => file.handle.transfer_id !== expected.transferIds[i])
    ) this.#throw({ code: 'DRAFT_CONFLICT', message: CHANGED_BEFORE_REMOVE })
    if (String(draft.revision) !== expected.revision) {
      this.#throw({ code: 'DRAFT_CONFLICT', message: 'the draft changed after it was confirmed' })
    }
  }

  setText(sessionId: string, text: string): PairedText {
    this.texts.push({ sessionId, text })
    const draft = this.#active(sessionId)
    if (draft === undefined) {
      this.#throw({ code: 'PERMISSION_DENIED', message: 'this device keeps no draft for this session: add a file to it first' })
    }
    draft.text = text
    draft.revision += 1
    return { draftId: draft.draftId, revision: String(draft.revision), text }
  }

  /** The next end of a draft fails, as one does when the host is out of contact. */
  refuseNextEnd(failure: ScriptedFailure = { code: 'HOST_NOT_CONFIGURED', message: 'the host is not connected' }): void {
    this.#endRefused = failure
  }

  #checkShown(sessionId: string, expected: ShownDraft): void {
    const current = this.kept(sessionId)
    const files = this.#active(sessionId)?.attachments
    if (
      current.draftId !== expected.draftId || current.revision !== expected.revision ||
      files?.length !== expected.transferIds.length ||
      files.some((file, i) => file.handle.transfer_id !== expected.transferIds[i])
    ) this.#throw({ code: 'DRAFT_CONFLICT', message: CHANGED_BEFORE_REMOVE })
  }

  #metadata(draft: HostDraft) {
    return draft.attachments.map(({ handle }) => {
      const { transfer_id, original_file_name, byte_len } = handle as AttachmentHandle
      return { transfer_id, original_file_name, byte_len }
    })
  }

  #eligible(sessionId: string, draft: HostDraft, opening: number): boolean {
    const current = this.kept(sessionId)
    return opening > 0 && draft.attachments.length > 0 && current.revision !== null &&
      this.recorded(draft.draftId) && !this.#submitted.has(draft) &&
      !current.discardPending && !current.discardUnknown
  }

  #takeOffer(sessionId: string, draft: HostDraft, opening: number): Release | undefined {
    const offer = this.#release.get(draft)
    this.#release.delete(draft)
    if (!offer || offer.opening !== opening || offer.revision !== draft.revision ||
      offer.files.length !== draft.attachments.length ||
      offer.files.some((file, i) => {
        const current = draft.attachments[i].handle as AttachmentHandle
        return file.transfer_id !== current.transfer_id || file.original_file_name !== current.original_file_name ||
          file.byte_len !== current.byte_len
      }) ||
      !this.#eligible(sessionId, draft, opening)) return undefined
    return offer
  }

  review(sessionId: string, expected: ShownDraft, opening: number): DraftReview & { localRelease?: string } {
    this.#checkShown(sessionId, expected)
    const draft = this.#active(sessionId)
    if (!draft) this.#throw({ code: 'DRAFT_CONFLICT', message: NO_DRAFT })
    if (this.#rejected?.draft === draft) this.rejectionSteps.push('review')
    const offer = this.#takeOffer(sessionId, draft, opening)
    if (offer) this.#release.set(draft, { ...offer, reviewed: true })
    return {
      ...(offer && { localRelease: offer.actionId }),
      draftId: draft.draftId,
      revision: String(draft.revision),
      attachments: this.#metadata(draft).map(handle => ({ handle }))
    }
  }

  end(sessionId: string, expected: ShownDraft, opening: number, nextAction: () => string, localRelease?: string): void {
    this.#checkShown(sessionId, expected)
    const draft = this.#active(sessionId)
    if (!draft) this.#throw({ code: 'DRAFT_CONFLICT', message: NO_DRAFT })
    if (this.#rejected?.draft === draft) this.rejectionSteps.push(localRelease === undefined ? 'discard' : 'remove')
    if (localRelease !== undefined) {
      // Check the current owner list again. A local release never asks the host to discard.
      const offer = this.#takeOffer(sessionId, draft, opening)
      if (!offer?.reviewed || localRelease !== offer.actionId) {
        this.#throw({ code: 'DRAFT_CONFLICT', message: CHANGED_BEFORE_REMOVE })
      }
      this.#drafts.delete(sessionId)
      return
    }
    this.#release.delete(draft)
    if (this.#endRefused !== null) {
      const failure = this.#endRefused
      this.#endRefused = null
      this.#throw(failure)
    }
    // A recorded prompt protects the host draft even after a worker refusal.
    if (this.recorded(draft.draftId)) {
      if (this.#eligible(sessionId, draft, opening)) {
        this.#release.set(draft, {
          actionId: nextAction(), opening, revision: draft.revision,
          files: this.#metadata(draft),
          reviewed: false
        })
      }
      this.#throw({ code: 'DRAFT_CONFLICT', message: CHANGED_BEFORE_REMOVE })
    }
    this.ended.push(sessionId)
    this.#drafts.delete(sessionId)
  }

  #matching(draft: HostDraft): Submitted | null {
    const saved = this.#submitted.get(draft)
    if (!saved || saved.revision !== draft.revision || saved.files.length !== draft.attachments.length ||
      saved.files.some((id, i) => id !== draft.attachments[i].handle.transfer_id)) return null
    return saved
  }

  /** The host records the reference before the worker accepts or refuses it. */
  recordPrompt(draftId: string): void {
    this.#recorded.add(draftId)
  }

  recorded(draftId: string): boolean {
    return this.#recorded.has(draftId)
  }

  refuseNextPrompt(): void {
    this.#nextPrompt = 'refused'
  }

  /** Publish the marker, then lose contact before the controller records the draft. */
  interruptNextPrompt(): void {
    this.#nextPrompt = 'interrupted'
  }

  rejectNextChannelDraft(): void {
    this.#nextPrompt = 'channel'
  }

  rejectNextFilePrompt(): void {
    this.#nextPrompt = 'invalid'
  }

  // Keep a reference to the recorded host draft even when the phone drops its entry.
  recordRejectedPrompt(sessionId: string, draftId: string): void {
    const draft = this.#active(sessionId)
    if (!draft || draft.draftId !== draftId || !this.#matching(draft)) throw new Error('Missing staged file prompt')
    this.recordPrompt(draftId)
    this.#rejected = { owner: this.#owner(), draft }
    this.rejectionSteps.push('record')
  }

  rejectedDraft() {
    if (!this.#rejected || this.#rejected.owner !== this.#owner()) return null
    const { draftId, revision, attachments, text } = this.#rejected.draft
    return { draftId, revision: String(revision), transferIds: attachments.map(file => file.handle.transfer_id), text }
  }

  takePromptOutcome(): 'refused' | 'interrupted' | 'invalid' | 'channel' | null {
    const outcome = this.#nextPrompt
    this.#nextPrompt = null
    return outcome
  }

  /** An edit detaches removal authority, but the original delivery can still be read. */
  delivery(sessionId: string): Submitted | Retired | undefined {
    const entry = this.#drafts.get(sessionId)
    return entry && !('retired' in entry) ? this.#submitted.get(entry) : entry
  }

  /** A delayed answer belongs to the record that was current at the press. */
  capturePrompt(sessionId: string, draftId: string, actionId: string, localId: string | null = null,
    method = 'agent.prompt.submit'): (applied: boolean) => void {
    const drafts = this.#drafts
    const draft = this.#active(sessionId)
    if (draft?.draftId !== draftId) return () => undefined
    this.#release.delete(draft)
    const saved = { draftId, actionId, method, localId, revision: draft.revision,
      files: draft.attachments.map(({ handle }) => handle.transfer_id) }
    this.#submitted.set(draft, saved)
    return (applied) => {
      if (drafts.get(sessionId) === draft && this.#matching(draft) === saved) {
        this.#finish(drafts, sessionId, draft, saved, applied)
      }
    }
  }

  #finish(drafts: Map<string, HostDraft | Retired>, sessionId: string, draft: HostDraft,
    saved: Submitted, applied: boolean): void {
    if (drafts === this.#drafts && this.kept(sessionId).discardPending) return
    if (applied) {
      drafts.set(sessionId, { retired: true, draftId: draft.draftId, actionId: saved.actionId, method: saved.method })
    }
    this.#submitted.delete(draft)
  }

  settlePrompt(sessionId: string, actionId: string, applied: boolean): void {
    const draft = this.#active(sessionId)
    const saved = draft && this.#matching(draft)
    if (draft && saved?.actionId === actionId) this.#finish(this.#drafts, sessionId, draft, saved, applied)
  }

  /** The prompt named the draft and the host took it: the draft is the session's now. */
  sent(sessionId: string): void {
    this.#drafts.delete(sessionId)
  }

  /** The text the host holds for a session's draft, or null. */
  textOf(sessionId: string): string | null {
    return this.#active(sessionId)?.text ?? null
  }

  // What a test scripts.

  /** What the application left from an earlier run, as `uploadsOpen` lists it. */
  leave(entries: readonly OpenUpload[]): void {
    this.#saved.set(this.#owner(), [...entries])
  }

  progress(key: string, done: number, of: number): void {
    const live = this.#need(key)
    live.state = 'sending'
    live.stage = 'sending'
    live.done = done
    live.of = of
  }

  pause(key: string): void {
    this.#need(key).state = 'paused'
  }

  /** A lost connection came back: the application reads what the host holds before it goes on. */
  resume(key: string): void {
    const live = this.#need(key)
    live.state = 'sending'
    live.stage = 'resuming'
  }

  /** Every chunk is held and the handle is being published. */
  publishing(key: string): void {
    const live = this.#need(key)
    live.state = 'sending'
    live.stage = 'publishing'
    live.done = live.of
  }

  finish(key: string): void {
    const live = this.#need(key)
    this.#live.delete(key)
    // Native code lists a published upload until the bind succeeds.
    this.#left(live.owner).push({
      key,
      sessionId: live.sessionId,
      fileName: live.name,
      byteLen: live.byteLen,
      state: 'published',
      stage: 'published',
      acknowledgedChunks: live.of,
      chunks: live.of,
      handle: live.handle,
      said: null
    })
    live.resolve(live.handle)
  }

  refuse(key: string, failure: ScriptedFailure): void {
    const live = this.#need(key)
    this.#live.delete(key)
    live.reject(failure)
  }

  /** The command fails and the application keeps the upload, paused: a failed journal write does this. */
  refuseRetaining(key: string, failure: ScriptedFailure): void {
    const live = this.#need(key)
    live.state = 'paused'
    live.reject(failure)
  }

  refuseNext(failure: ScriptedFailure): void {
    this.#refuseNext = failure
  }

  refuseNextBind(failure: ScriptedFailure): void {
    this.#bindRefusal = failure
  }

  /** What the next cancels answer: released, already published and kept, kept to be finished, or nothing the host holds. */
  answerCancelsWith(state: UploadCancelled['state'], said: string | null = null): void {
    this.#cancelState = state
    this.#askedSaid = said
  }

  /** The next cancel fails after the application has recorded it, as a call does when the host is out of reach. */
  failNextCancel(failure: ScriptedFailure): void {
    this.#cancelFailure = failure
  }

  /** The application finished the cancel it kept: the host released the reservation and the upload is gone. */
  finishAskedCancel(key: string): void {
    const live = this.#live.get(key)
    if (live !== undefined) {
      this.#live.delete(key)
      live.reject({ code: 'PERMISSION_DENIED', message: CANCELLED_WORDS })
    }
    const owner = live ? live.owner : this.#owner()
    this.#saved.set(owner, this.#left(owner).filter((each) => each.key !== key))
  }

  /** Holds the host's answer to a cancel until `releaseCancels`. */
  holdCancels(): void {
    let release: () => void = () => undefined
    const promise = new Promise<void>((resolve) => {
      release = resolve
    })
    this.#cancelGate = { promise, release }
  }

  releaseCancels(): void {
    this.#cancelGate?.release()
    this.#cancelGate = null
  }

  #start(sessionId: string, text: string): HostDraft {
    this.#draftCounter += 1
    const draft: HostDraft = {
      draftId: `00000000-0000-4000-8000-${String(this.#draftCounter).padStart(12, '0')}`,
      revision: 1,
      text,
      attachments: []
    }
    this.#drafts.set(sessionId, draft)
    return draft
  }

  #markAsked(key: string, owner: Owner): void {
    const live = this.#live.get(key)
    if (live && live.owner === owner) live.state = 'cancelAsked'
    this.#saved.set(owner, this.#left(owner).map((each) => (each.key === key ? { ...each, state: 'cancelAsked' } : each)))
  }

  #need(key: string): Live {
    const live = this.#live.get(key)
    if (live === undefined) throw new Error(`no upload ${key} is open`)
    return live
  }
}
