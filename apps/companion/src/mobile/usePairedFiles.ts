/**
 * What the composer does with the files it sends to a host the phone is paired with.
 *
 * The page hands a picked file to the application, which owns the upload from there: this sends
 * it under a key of the page's choosing, shows where it stands from the store (`PairedUploads`),
 * adds it to the draft the device keeps for the session when it is published, cancels it, and ends
 * the draft when the person takes a bound file off. A file the application kept from before a
 * restart is shown on its own session's composer.
 */

import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'

import { useApp } from '../app/state'
import { submittedDraft, type Submission } from '../model/receipts'
import type { Draft, DraftAttachment } from '../model/drafts'
import type { AttachmentHandle, HostPort, PromptDraft, SessionSubject } from '../host/port'
import { failureCode, failureRetry, failureWords } from '../host/port'
import { checkedReview, type ClearReview } from './model/draft-review'
import { portUnderMark } from '../host/stamped'
import { attachContribution } from '../model/manual-paths'
import type { UploadRow } from '../model/paired-uploads'
import { leavesOutcomeUnknown } from '../model/receipts'
import { boundIdsOf, isReset, keptHandlesOf, lineOf, ResetError } from '../model/paired-uploads'
import { CHANGED_BEFORE_REMOVE, DISCARD_PENDING, REMOVE_FIRST, UPDATE_THE_HOST_TO_END_A_DRAFT, refusalOf, wordsOf } from '../model/transfer-words'
import { ask } from './model/call'
import type { Hold } from './model/press-claim'
import { useAfterRelease } from './session/use-after-release'
import { isUnreadable, readHanded } from './model/handover'
import type { Picked } from './model/media'
import type { Surface } from './platform'

/** A key for an upload: a UUID, which is what the application names an upload by. */
function newKey(): string {
  const made = globalThis.crypto
  if (typeof made.randomUUID === 'function') return made.randomUUID()
  const bytes = made.getRandomValues(new Uint8Array(16))
  bytes[6] = (bytes[6] ?? 0) & 0x0f | 0x40
  bytes[8] = (bytes[8] ?? 0) & 0x3f | 0x80
  const hex = [...bytes].map((byte) => byte.toString(16).padStart(2, '0')).join('')
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`
}

/** The card of a file the draft the device keeps holds, bound: its key is the transfer's. */
function cardOf(handle: AttachmentHandle, key = `file-${handle.transfer_id}`): DraftAttachment {
  return {
    localId: key,
    transferId: handle.transfer_id,
    name: handle.original_file_name,
    byteLen: Number(handle.byte_len),
    mediaType: handle.declared_media_type,
    presentedAsImage: handle.presented_as_image,
    upload: 'uploaded',
    acceptedUpstream: false,
    handle
  }
}

/** A paired draftCreate reads the device's record. A lost or partial answer cannot establish its files. */
export async function readKeptDraft(port: HostPort, sessionId: string, subject: SessionSubject) {
  const connection = await port.connectionState()
  if (connection.environment_id === null) throw new Error('')
  const made = await port.draftCreate(
    {
      environment_id: connection.environment_id,
      device_id: null,
      session_id: sessionId,
      application_instance_id: null,
      text: ''
    },
    subject
  )
  const view = made.value
  if (
    made.answer_lost !== false || typeof view !== 'object' || view === null ||
    !('attachments' in view && Array.isArray(view.attachments)) ||
    !('made' in view && 'draftId' in view && 'revision' in view) ||
    !('discardPending' in view && typeof view.discardPending === 'boolean') ||
    !('discardUnknown' in view && typeof view.discardUnknown === 'boolean') ||
    !('submittedActionId' in view && (view.submittedActionId === null ||
      (view.made && typeof view.submittedActionId === 'string' &&
        /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(view.submittedActionId)))) ||
    !('submittedLocalId' in view && (view.submittedLocalId === null ||
      (view.submittedActionId !== null && typeof view.submittedLocalId === 'string' &&
        view.submittedLocalId.startsWith('local:' + sessionId + ':') && view.submittedLocalId.length <= 80))) ||
    (!view.made && (view.discardPending || view.discardUnknown)) ||
    !(view.made === true && typeof view.draftId === 'string' && view.draftId.trim() !== '' &&
      (view.revision === null || (typeof view.revision === 'string' && /^\d+$/.test(view.revision))) ||
      view.made === false && view.draftId === null && view.revision === null && view.attachments.length === 0)
  ) throw new Error('')
  const held = keptHandlesOf(view)
  const boundIds = boundIdsOf(view)
  if (
    held.length !== view.attachments.length || boundIds.size !== held.length ||
    held.some((file) => !file.transfer_id || (file.session_id !== null && file.session_id !== sessionId))
  ) throw new Error('')
  return {
    draftId: view.draftId, revision: view.revision, held, boundIds,
    discardPending: view.discardPending, discardUnknown: view.discardUnknown,
    submittedActionId: view.submittedActionId,
    original: view.submittedLocalId && view.draftId && view.revision ? {
      localId: view.submittedLocalId, draftId: view.draftId, revision: view.revision,
      transferIds: held.map(file => file.transfer_id)
    } : null
  }
}

type Kept = Awaited<ReturnType<typeof readKeptDraft>>

const APPLIED_WITHOUT_PROOF = 'The host applied the earlier prompt. Check the saved text before sending it again.'
const REMOVED_FROM_PHONE = 'Removed from this phone. The computer keeps its copy.'
const REMOVED_WITH_PROMPT = 'Removed from this phone. The computer keeps its copy, and the prompt can still run.'
const REMOVED_CLEAR_OPEN = 'Removed from this phone. This sent nothing to the computer, and the earlier Clear may have worked.'
const REMOVED_CLEAR_OPEN_WITH_PROMPT =
  'Removed from this phone. This sent nothing to the computer. The earlier Clear may have worked, and the prompt can still run.'
const RECONNECT_TO_REMOVE = 'Reconnect to the computer to remove this draft.'
const PROMPT_UNCONFIRMED = 'The computer has not answered the earlier prompt. The draft stays on this phone.'
const PROMPT_NOT_SAVED = 'This phone could not save the earlier prompt. The draft stays on this phone.'

/**
 * What a removal from the phone says. It sends nothing, so it cannot say that the computer still has the draft
 * while a Clear that was sent earlier is pending or unconfirmed: that Clear may have ended it.
 */
export function removedWords(clearOpen: boolean, promptWaits: boolean): string {
  if (clearOpen) return promptWaits ? REMOVED_CLEAR_OPEN_WITH_PROMPT : REMOVED_CLEAR_OPEN
  return promptWaits ? REMOVED_WITH_PROMPT : REMOVED_FROM_PHONE
}

/** What an earlier prompt of the session says of its draft: the draft it names, if its row names one, and whether the host still owes it an outcome. */
export interface PromptOfDraft {
  readonly draftId: string | null
  readonly files: boolean
  readonly waiting: boolean
  /** The host performed it: the draft is the session's then, and a read of the kept draft says if the host kept any. */
  readonly applied: boolean
}

/** The old note can leave after another bind. The native store still owns every file. */
export function laterBind(entry: Submission, saved: Kept): boolean {
  const sent = submittedDraft(entry)
  return !!sent && saved.draftId === sent.draftId && saved.submittedActionId === null &&
    !saved.discardPending && !saved.discardUnknown && saved.revision !== null &&
    /^[1-9][0-9]{0,19}$/.test(saved.revision) && BigInt(saved.revision) > BigInt(sent.revision) &&
    BigInt(saved.revision) <= 18446744073709551615n &&
    saved.held.length > sent.transferIds.length && saved.held.length <= 4096 &&
    sent.transferIds.every((id, i) => saved.held[i].transfer_id === id)
}

interface Saved {
  readonly sessionId: string
  readonly cycle: number
  readonly draftId: string
  readonly revision: string | null
  readonly discardPending: boolean
  readonly discardUnknown: boolean
  readonly submittedActionId: string | null
  readonly original: Kept['original']
  readonly heldAfterDelivery: boolean
  readonly newerReview: boolean
  /** The host refused a Clear of this draft: the person still leaves it by Remove from phone. */
  readonly clearRefused: boolean
}

function needsClearCheck(saved: Saved) {
  return saved.discardPending || (saved.discardUnknown && saved.revision === null)
}

function needsCheck(saved: Saved) {
  return saved.heldAfterDelivery || saved.newerReview || needsClearCheck(saved)
}

interface Decision extends ClearReview {
  readonly key: string | null
  readonly current: () => boolean
  readonly local: object
  readonly serial: number
}

/** What the composer needs of the files it sends over a paired connection. */
export interface PairedFiles {
  readonly removal: { readonly target: string; readonly owner: () => string }
  readonly checking: boolean
  readonly review: (ClearReview & Pick<Decision, 'serial'>) | null
  readonly checkDraft: () => void
  /**
   * Remove from phone is offered: a prompt that the host did not perform names the draft, or the draft is not
   * confirmed, is held after a send, has a Clear pending or unconfirmed, or had its Clear refused.
   */
  readonly canRemove: boolean
  /** Removes this phone's copy of the draft and its files. It asks the host for nothing. */
  readonly removeFromPhone: () => void
  readonly checkNotes: (entries: readonly Submission[], decide: (saved: Kept) => void) => () => void
  readonly settleApplied: (actionId: string, sent: Submission | undefined, releaseNote: (pairedRemoved: boolean) => void) => void
  readonly checkRequired: boolean
  readonly checkTarget: string | null
  readonly discardPending: boolean
  readonly discardUnknown: boolean
  readonly submittedActionId: string | null
  readonly original: Kept['original']
  readonly heldAfterDelivery: boolean
  readonly confirmClear: () => void
  readonly dismissReview: () => void
  /** No upload list was available. Only the local stored card can be removed. */
  readonly unlisted: boolean
  readonly interrupted: boolean
  readonly shown: Pick<PromptDraft, 'draftId' | 'revision'> | null
  /** A confirmed edit can leave the files on the composer with a newer revision. */
  readonly remember: (draftId: string, revision: string) => void
  /** The row of each file by its key, including the ones a restart found. */
  readonly rows: ReadonlyMap<string, UploadRow>
  /** The rows of this session that are not files on the composer. */
  readonly found: readonly UploadRow[]
  send(picked: Picked, file: File): void
  cancel(key: string): void
  /** Adds a file that was sent in full to the draft. */
  add(row: UploadRow): void
  /** Takes a file off the composer: ends the draft when the file is bound to it. */
  remove(key: string): void
}

export function usePairedFiles({
  active,
  alreadyApplied,
  busy,
  prompts,
  holdAction,
  sessionId,
  draft,
  nameSession,
  changeFiles,
  removed,
  surface
}: {
  /** Whether the host is one this device is paired with and in contact. */
  readonly active: boolean
  /** A receipt can outlive the screen that first showed it. */
  readonly alreadyApplied: (saved: Kept) => boolean
  /** A bound removal would discard the whole draft while this screen checks or sends it. */
  readonly busy: boolean
  /** The session's earlier prompts: the host keeps a draft that a recorded one names, and refuses to clear it. */
  readonly prompts: readonly PromptOfDraft[]
  /**
   * Makes sure that something other than the draft's marker holds the marker's action, and says how it stands:
   * kept (a row of the session holds it and the device saved the rows, or the host settled it), open (no row can
   * hold it and the host has not settled it) or unsaved (the device did not keep the rows). Remove from phone
   * calls it before the marker goes, so that no copy of the action is lost.
   */
  readonly holdAction: (actionId: string, original: Kept['original']) => Hold
  /** The phone this runs on: it decides how a picked file is read for the hand-over. */
  readonly surface: Surface
  readonly sessionId: string
  readonly draft: Draft
  readonly nameSession: () => Promise<SessionSubject>
  readonly changeFiles: (change: (files: readonly DraftAttachment[]) => readonly DraftAttachment[]) => void
  /** The files taken off the composer while their upload went on: nothing is said of them. */
  readonly removed: { readonly current: Set<string> }
}): PairedFiles {
  const { port, say, uploads, account, openings } = useApp()
  const rows = useSyncExternalStore(uploads.subscribe, uploads.snapshot)
  // The cycle moves when the files of an earlier sign-in were cleared: the application is read again.
  const cycle = useSyncExternalStore(uploads.subscribe, () => uploads.cycle)
  const files = draft.attachments
  const [unlisted, setUnlisted] = useState(false)
  const [shown, setShown] = useState<Saved | null>(null)
  const remember = useCallback((draftId: string | null, revision: string | null) => {
    setShown((prior) => {
      if (draftId === null) return null
      if (prior?.sessionId === sessionId && prior.cycle === cycle && prior.draftId === draftId) {
        return needsCheck(prior) ? prior : { ...prior, revision, submittedActionId: null, original: null }
      }
      return { sessionId, cycle, draftId, revision, discardPending: false, discardUnknown: false,
        submittedActionId: null, original: null, heldAfterDelivery: false, newerReview: false, clearRefused: false }
    })
  }, [sessionId, cycle])

  const found = useMemo(
    () => uploads.found(sessionId, new Set(files.map((file) => file.localId))),
    // `rows` changes whenever any row does.
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [uploads, sessionId, files, rows]
  )

  // What a reconciliation uses is the newest of these, whichever render it was made in.
  const latest = useRef({ files, nameSession, changeFiles, busy, alreadyApplied })
  useEffect(() => {
    latest.current = { files, nameSession, changeFiles, busy, alreadyApplied }
  })

  // Only a read that started after the receipt can decide the note. A replacement
  // screen or account invalidates that read even if the same files appear again.
  const pendingNotes = useRef<((saved: Kept) => void) | null>(null)
  const checkNotes = useCallback((entries: readonly Submission[], decide: (saved: Kept) => void) => {
    const opening = openings.tokenOf(sessionId)
    const changes = account.changes
    const turn = uploads.promptTurn(sessionId)
    const current = () => !!opening && openings.isCurrent(sessionId, opening) &&
      account.changes === changes && turn.current() && pendingNotes.current === finish
    const finish = (saved: Kept) => {
      if (!current()) return
      pendingNotes.current = null
      if (saved.draftId === null && entries.some(entry => !submittedDraft(entry))) say(APPLIED_WITHOUT_PROOF)
      decide(saved)
    }
    pendingNotes.current = finish
    void uploads.reconcile(sessionId).then(() => {
      if (current() && !uploads.ready(sessionId)) return uploads.reconcile(sessionId)
    })
    return () => {
      if (pendingNotes.current === finish) pendingNotes.current = null
    }
  }, [openings, sessionId, account, uploads, say])

  // The application's account of the uploads, and the draft it keeps for this session: what a
  // restart or a change of account left is shown, and a file the composer kept is said to be on the
  // draft or not. The session is not ready until its kept draft has been read and shown.
  useEffect(() => {
    if (!active) return
    let attached = true
    const detach = uploads.attach(sessionId, {
      read: async () => {
        // The listing decides which cards the application still knows. A session whose list cannot be
        // read is not reconciled: its stored cards are neither offered nor dropped until a later read.
        const decide = pendingNotes.current
        if (attached) setUnlisted(false)
        const listed = await uploads.restore()
        if (listed === null) {
          if (attached) setUnlisted(true)
          throw new Error('')
        }
        const subject = await latest.current.nameSession()
        return { listed, decide, ...(await readKeptDraft(port, sessionId, subject)) }
      },
      apply: ({ listed, decide, ...saved }) => {
        const { held, boundIds, draftId, revision, discardPending, discardUnknown, submittedActionId } = saved
        const applied = latest.current.alreadyApplied(saved)
        setShown((prior) => draftId === null ? null : {
          sessionId, cycle, draftId, revision, discardPending, discardUnknown, submittedActionId, original: saved.original,
          clearRefused: prior?.clearRefused === true && prior.sessionId === sessionId &&
            prior.cycle === cycle && prior.draftId === draftId && prior.revision === revision,
          newerReview: (applied && submittedActionId === null) ||
            (prior?.newerReview === true && prior.sessionId === sessionId &&
              prior.cycle === cycle && prior.draftId === draftId && prior.revision === revision),
          heldAfterDelivery: (applied && submittedActionId !== null) || (prior?.heldAfterDelivery === true && prior.sessionId === sessionId &&
            prior.cycle === cycle && prior.draftId === draftId && prior.revision === revision &&
            prior.submittedActionId === submittedActionId)
        })
        const { files: composer, changeFiles: change } = latest.current
        // The stored drafts keep no account, so a restart restores the cards of whoever was signed in
        // before. A card is kept only for a file this window has a row for, the application lists for
        // the account in force, or the kept draft holds; any other is dropped from the composer.
        const listedIds = new Set(listed.flatMap((view) => (view.handle ? [view.handle.transfer_id] : [])))
        const known = (file: DraftAttachment): boolean =>
          file.handle === null ||
          listedIds.has(file.handle.transfer_id) ||
          boundIds.has(file.handle.transfer_id) ||
          uploads.snapshot().has(file.localId)
        const foreign = new Set(
          composer
            .filter((file) => file.upload === 'uploaded' && file.handle !== null && !known(file))
            .map((file) => file.localId)
        )
        // A completed bind can outlive its window. Only a complete read in this session's
        // turn can supersede a settled row. Leave uploads and local binds in progress alone.
        const settled = new Map<string, UploadRow>()
        for (const row of uploads.snapshot().values()) {
          if (row.sessionId !== sessionId || row.awaited || !row.handle) continue
          const id = row.handle.transfer_id
          if (row.phase.kind === 'bound' && !boundIds.has(id)) {
            const kept = listed.find((entry) =>
              entry.sessionId === sessionId && entry.state === 'published' && entry.handle?.transfer_id === id
            )
            uploads.forget(row.key)
            if (kept?.key === row.key) uploads.noteFiles([{ row, bound: false }])
            else foreign.add(row.key)
          } else if (row.phase.kind === 'bound' || row.phase.kind === 'kept') {
            settled.set(id, row)
          }
        }
        // Keep the window's keys and the device's order, including a card that was only listed.
        const confirmed = held.flatMap((handle) => {
          const id = handle.transfer_id
          const row = settled.get(id)
          if (!row && uploads.hasTransfer(id)) return []
          const own = composer.find((file) => file.handle?.transfer_id === id)
          if (row?.phase.kind === 'kept') uploads.forget(row.key)
          return [cardOf(handle, row?.key ?? own?.localId)]
        })
        const confirmedKeys = new Set(confirmed.map((file) => file.transferId))
        const onDraft = (file: DraftAttachment): boolean =>
          file.upload === 'uploaded' && file.handle !== null && confirmedKeys.has(file.handle.transfer_id)
        const previous = composer.filter(onDraft)
        if (foreign.size > 0 || previous.length !== confirmed.length || previous.some((file, i) => file.localId !== confirmed[i]?.localId)) {
          change((current) => {
            let index = 0
            const next = current.flatMap((file) => {
              if (foreign.has(file.localId)) return []
              if (!onDraft(file)) return [file]
              const nextBound = confirmed[index++]
              return nextBound ? [nextBound] : []
            })
            return [...next, ...confirmed.slice(index)]
          })
        }
        const kept = composer.filter((file) =>
          file.upload === 'uploaded' && file.handle !== null && !onDraft(file) && !foreign.has(file.localId)
        )
        uploads.noteFiles([...kept, ...confirmed].map((file) => ({
          row: {
            key: file.localId,
            sessionId,
            name: file.name,
            byteLen: file.byteLen,
            phase: { kind: 'bound' },
            handle: file.handle,
            note: null,
            awaited: false
          },
          bound: onDraft(file)
        })))
        decide?.(saved)
      }
    })
    void uploads.reconcile(sessionId)
    return () => {
      attached = false
      detach()
    }
  }, [active, sessionId, uploads, port, cycle])

  /**
   * Adds a published file to the draft the device keeps for this session.
   *
   * The bind names the session and no application: the request's subject carries the session, and the
   * host refuses a draft whose parameters name another application than the subject's. The
   * conversation the draft is for is guarded here, in the composer's own draft, and a prompt names
   * its instance and revision itself.
   */
  const bind = useCallback(
    async (handle: AttachmentHandle): Promise<void> => {
      // A reset while the session is named leaves the file unbound: it belongs to an earlier sign-in.
      const still = uploads.guard()
      const subject = await nameSession()
      still()
      const reply = await port.draftAddAttachment(
        {
          session_id: sessionId,
          text: draft.text,
          transfer_id: handle.transfer_id,
          contribution: attachContribution(handle)
        },
        subject
      ).catch((failure: unknown) => {
        // Read the unresolved revision before offering Clear. This bind still holds the turn.
        still()
        if (failureCode(failure) === 'DRAFT_CONFLICT' || failureWords(failure) === REMOVE_FIRST) void uploads.reconcile(sessionId)
        throw failure
      })
      still()
      const bound = reply.value
      if (
        reply.answer_lost || !bound || typeof bound !== 'object' ||
        !('draftId' in bound && typeof bound.draftId === 'string') ||
        !('revision' in bound && typeof bound.revision === 'string')
      ) throw new Error(CHANGED_BEFORE_REMOVE)
      remember(bound.draftId, bound.revision)
    },
    [nameSession, port, sessionId, uploads, draft.text, remember]
  )

  // The phone hands native code one file at a time, from its read to the application's answer, on
  // every session's screen: the read copies the file into memory, and two files at once would hold
  // both. A reset ends the wait for the application's answer; a read or a host call that began
  // before it still holds the next file until it ends. A file picked while another is going says
  // so, and is not read until its turn; the store keeps the order, so that it holds after the
  // person leaves this screen.
  const send = useCallback(
    (picked: Picked, file: File) => {
      const key = newKey()
      changeFiles((current) => [
        ...current,
        {
          localId: key,
          transferId: null,
          name: picked.name,
          byteLen: picked.byteLen,
          mediaType: picked.mediaType,
          presentedAsImage: false,
          upload: 'uploading',
          acceptedUpstream: false,
          handle: null
        }
      ])
      const settle = (change: Partial<DraftAttachment>) => {
        changeFiles((current) => current.map((each) => (each.localId === key ? { ...each, ...change } : each)))
      }
      // A reset while the file is read or the session is named sends nothing: the file is the earlier
      // sign-in's, and its card is already off the composer.
      const still = uploads.guard()
      const moved = (): boolean => {
        try {
          still()
          return false
        } catch {
          return true
        }
      }
      if (uploads.handing) uploads.queue({ key, sessionId, name: picked.name, byteLen: picked.byteLen })
      const work = (): Promise<void> => {
        // The account changed while the file waited: it is the earlier sign-in's, and is never read.
        if (moved()) return Promise.resolve()
        // The person cancelled it while it waited: it is never read.
        if (uploads.takeEarlyCancel(key)) {
          settle({ upload: 'failed' })
          return Promise.resolve()
        }
        // Its turn has come and the read begins: the file no longer waits, and the card shows it is
        // being read, as a file that waited for none does.
        uploads.forget(key)
        return ask(() => readHanded(file, picked.name, surface))
        .then(async (handed) => {
          still()
          const subject = await nameSession()
          still()
          return await uploads.send({ key, sessionId, subject, file: handed }, bind)
        })
        .then((handle) => {
          settle({
            transferId: handle.transfer_id,
            name: handle.original_file_name,
            byteLen: Number(handle.byte_len),
            mediaType: handle.declared_media_type,
            presentedAsImage: handle.presented_as_image,
            upload: 'uploaded',
            handle
          })
          if (removed.current.has(key)) return
          const row = uploads.snapshot().get(key)
          if (row?.phase.kind === 'bound') say(`${handle.original_file_name} is sent and added to this draft.`)
          else if (row !== undefined) say(`${handle.original_file_name}: ${lineOf(row.phase).text}`, 'danger')
        })
        .catch((failure: unknown) => {
          // Whatever the failure, once the account changed the earlier sign-in's file shows nothing:
          // not its row, its name or its size, and no announcement.
          if (isReset(failure) || moved()) return
          // The application keeps the file for the account it was picked under and answered this call
          // before the page's own reset: nothing failed, so the card stays and nothing is announced.
          if (refusalOf(failure).kind === 'held-for-account') return
          settle({ upload: 'failed' })
          if (removed.current.has(key)) return
          // The web view would not give the file up: nothing was handed over, and the card says so
          // rather than that the person cancelled.
          if (isUnreadable(failure)) {
            uploads.unreadable({ key, sessionId, name: picked.name, byteLen: picked.byteLen })
            say(`${picked.name} could not be read from the phone.`, 'danger')
            return
          }
          const refusal = refusalOf(failure)
          // The person cancelled it, and the file's own line says so.
          if (refusal.kind === 'cancelled') return
          // The failure ended the file's turn before the application was told of it, so there is no
          // upload to show: the row says why and offers Remove, in place of the cancel.
          if (uploads.snapshot().get(key) === undefined) {
            uploads.refuse({ key, sessionId, name: picked.name, byteLen: picked.byteLen, refusal })
          }
          say(`${picked.name} was not sent: ${refusal.words || failureWords(failure)}`, 'danger')
        })
      }
      uploads.handOver(work)
    },
    [bind, changeFiles, nameSession, removed, say, sessionId, surface, uploads]
  )

  const cancel = useCallback(
    (key: string) => {
      if (uploads.snapshot().get(key) === undefined) {
        // The card is on the screen while the file is read, before the application has been told of
        // it: the cancel is kept, nothing is handed over, and the card says so at once.
        const file = files.find((each) => each.localId === key)
        if (file?.upload !== 'uploading') return
        void uploads.cancel(key)
        changeFiles((current) => current.map((each) => (each.localId === key ? { ...each, upload: 'failed' } : each)))
        say(`${file.name}: ${lineOf({ kind: 'cancelled', released: null }).text}`)
        return
      }
      void uploads.cancel(key).then(() => {
        const row = uploads.snapshot().get(key)
        if (row !== undefined) {
          const said = row.phase.kind === 'cancelAsked' && row.phase.said !== null ? ` ${row.phase.said}` : ''
          say(`${row.name}: ${lineOf(row.phase).text}${said}`)
        }
        if (row?.phase.kind === 'cancelled') {
          changeFiles((current) => current.map((each) => (each.localId === key ? { ...each, upload: 'failed' } : each)))
        }
      })
    },
    [changeFiles, files, say, uploads]
  )

  const add = useCallback(
    (row: UploadRow) => {
      if (latest.current.busy || cycle !== uploads.cycle || !uploads.ready(sessionId)) return
      if (uploads.snapshot().get(row.key)?.phase.kind !== 'kept') return
      const { handle } = row
      if (handle === null) return
      // The card that stands for this file takes its handle: a file a restart found is not on the
      // composer yet and goes there as a sent file, and one whose call the application answered while
      // it kept the file for its account is on the composer as `uploading` and becomes the sent file.
      const sent: DraftAttachment = {
        localId: row.key,
        transferId: handle.transfer_id,
        name: handle.original_file_name,
        byteLen: Number(handle.byte_len),
        mediaType: handle.declared_media_type,
        presentedAsImage: handle.presented_as_image,
        upload: 'uploaded',
        acceptedUpstream: false,
        handle
      }
      const card = files.find((each) => each.localId === row.key)
      if (card === undefined) {
        changeFiles((current) => [...current, sent])
      } else if (card.upload === 'uploading') {
        changeFiles((current) =>
          current.map((each) => (each.localId === row.key && each.upload === 'uploading' ? sent : each))
        )
      }
      void uploads
        .bind(row.key, handle, bind)
        .then(() => {
          const after = uploads.snapshot().get(row.key)
          if (after?.phase.kind === 'bound') {
            // A file added again follows any file bound since its first attempt.
            void uploads.reconcile(sessionId)
            say(`${handle.original_file_name} is sent and added to this draft.`)
          } else if (after !== undefined) say(`${handle.original_file_name}: ${lineOf(after.phase).text}`, 'danger')
        })
        .catch((failure: unknown) => {
          // A reset ended the bind: the file belongs to an earlier sign-in, and nothing is said of it.
          if (!isReset(failure)) throw failure
        })
    },
    [bind, changeFiles, cycle, files, say, sessionId, uploads]
  )

  const [settling, setSettling] = useState(0)
  const settleApplied = useCallback((actionId: string, sent: Submission | undefined, releaseNote: (pairedRemoved: boolean) => void) => {
    const opening = openings.tokenOf(sessionId)
    if (!opening || !active || cycle !== uploads.cycle) return
    const mark = account.current
    const turn = uploads.promptTurn(sessionId)
    const current = () => turn.current() && openings.isCurrent(sessionId, opening) && account.current === mark
    setSettling((n) => n + 1)
    void turn.run(async () => {
      if (!current()) return
      const subject = await nameSession()
      if (!current()) return
      const saved = await readKeptDraft(portUnderMark(port, mark), sessionId, subject)
      if (!current()) return
      if (saved.draftId === null && (!sent || !submittedDraft(sent))) {
        say(APPLIED_WITHOUT_PROOF)
      } else if (saved.draftId === null || (sent && laterBind(sent, saved))) releaseNote(saved.draftId === null)
    }).catch(() => {
      if (current()) say('Check the saved draft before sending again.', 'danger')
    }).finally(async () => {
      if (current()) await uploads.reconcile(sessionId)
      // The refresh can succeed after a failed first read. Only the native marker
      // on the refreshed record identifies the copy that still needs review.
      if (current()) setShown((saved) => saved?.sessionId === sessionId && saved.cycle === cycle &&
        saved.submittedActionId === actionId ? { ...saved, heldAfterDelivery: true } : saved)
      setSettling((n) => n - 1)
    })
  }, [account, active, cycle, nameSession, openings, port, say, sessionId, uploads])

  const [offered, setDecision] = useState<Decision | null>(null)
  // CommitButton acts on pointerup. Let its tap finish before a new sheet takes focus.
  const [decision] = useAfterRelease(offered)
  const [checking, setChecking] = useState(false)
  const pending = useRef(false)
  const serial = useRef(0)
  // Personal hosts keep their uploads across account changes, so a change
  // of account need not cause a render. Withdraw the old decision on that event.
  const [withdrawn, withdraw] = useState(0)
  useEffect(() => {
    if (!decision) return
    const changes = account.changes
    let watching = true
    const stop = port.onAccount(() => {
      if (watching && account.changes !== changes) withdraw(decision.serial)
    }).catch(() => undefined)
    return () => {
      watching = false
      void stop.then((off) => off?.())
    }
  }, [account, decision, port])
  const live = (choice: Decision) =>
    choice.serial !== withdrawn && active && choice.current() && uploads.ready(sessionId)
  // The same tap can return a refusal before its click. Keep only that review
  // over the field, and only while its refreshed record is still current.
  const [refused, setRefused] = useState<{ choice: Decision; local: Saved } | null>(null)
  const finishing = offered === null && (shown === null ||
    (refused !== null && refused.choice === decision && refused.local === shown))
  const review = decision && live(decision) && (finishing || (offered && decision.local === shown)) ? decision : null
  if (offered && (!live(offered) || offered.local !== shown)) setDecision(null)

  // Drop the review as it leaves. Keep the file names out of the announcement.
  const [notice, setNotice] = useState<object | null>(null)
  if (refused && !review) {
    setRefused(null)
    if (!offered && shown === refused.local && live(refused.choice)) setNotice({})
  }
  useEffect(() => {
    if (notice) say('Clear failed. The files are still on this draft.', 'danger')
  }, [notice, say])

  // A pending bind can leave a visible list with no known revision. It cannot authorise an edit.
  const visible = shown?.sessionId === sessionId && shown.cycle === cycle && shown.draftId.trim() !== ''
  const shownId = visible ? shown.draftId : null
  // The prompts that the host's draft is tied to: one that names this draft, and one that names none and may carry files.
  // A prompt that the host performed ties nothing: the draft it used is gone unless a read of the kept draft says otherwise.
  const tied = shownId === null ? [] : prompts.filter((prompt) => !prompt.applied &&
    (prompt.draftId === shownId || (prompt.draftId === null && prompt.waiting && prompt.files)))
  const promptWaits = tied.some((prompt) => prompt.waiting)

  const actOnDraft = useCallback((key: string | null, action: 'read' | 'remove' | 'local' | Decision) => {
    const opening = openings.tokenOf(sessionId)
    if (action === 'local' && (!opening || !active)) {
      // The button stays while the computer is out of contact: a press then says why nothing happens.
      say(RECONNECT_TO_REMOVE, 'danger')
      return
    }
    if (!opening || !active || latest.current.busy || pending.current ||
      cycle !== uploads.cycle || !uploads.ready(sessionId)) return
    if (typeof action === 'object' && (!action.current() || action.local !== shown)) return

    const row = key === null ? null : uploads.snapshot().get(key)
    const bound = [...files.map((file) => rows.get(file.localId)), ...found]
      .filter((file) => file?.phase.kind === 'bound' && file.sessionId === sessionId)
    const transferIds = bound.flatMap((file) => file?.handle?.transfer_id ? [file.handle.transfer_id] : [])
    if (
      !shown || shown.sessionId !== sessionId || shown.cycle !== cycle ||
      transferIds.length !== bound.length || new Set(transferIds).size !== transferIds.length ||
      (key === null ? transferIds.length !== 0 : !row?.handle || !transferIds.includes(row.handle.transfer_id))
    ) {
      void uploads.reconcile(sessionId)
      say(CHANGED_BEFORE_REMOVE, 'danger')
      return
    }
    if (action === 'remove' && needsCheck(shown)) return
    const expected = typeof action === 'object'
      ? action.expected
      : { draftId: shown.draftId, revision: shown.revision, transferIds }
    const mark = account.current
    const marked = portUnderMark(port, mark)
    const changes = account.changes
    const screen = uploads.promptTurn(sessionId)
    const current = () => screen.current() && openings.isCurrent(sessionId, opening) &&
      account.current === mark && account.changes === changes
    const press = { expected, opening }
    pending.current = true
    setChecking(true)
    if (key !== null) removed.current.add(key)
    let reading = action === 'read'
    const refusedClear = action !== 'read'
    let next: Decision | null = null
    let unconfirmed = false
    void uploads.end(sessionId, key, async () => {
      if (!current()) throw new ResetError()
      if (action === 'local') {
        // The marker holds the action of the prompt that used this draft, and goes with the record. Something else
        // holds the action first (a row the device has kept, or the host's word that it is settled), or the press
        // stops and nothing is deleted. The press names the marker it saw, so a marker that it did not see stays.
        const marker = shown.submittedActionId
        if (marker !== null) {
          const held = holdAction(marker, shown.original)
          if (held !== 'kept') throw new Error(held === 'open' ? PROMPT_UNCONFIRMED : PROMPT_NOT_SAVED)
        }
        // Remove from phone asks the host nothing: the host keeps its draft until its own Clear.
        await marked.draftRemoveLocal(sessionId, expected, marker)
        if (!current()) throw new ResetError()
        return true
      }
      const subject = await nameSession()
      if (!current()) throw new ResetError()
      // A passive read can report the native record. Only a deliberate Check may resolve it.
      const refresh = async (): Promise<Saved> => {
        if (!current()) throw new ResetError()
        const saved = await readKeptDraft(marked, sessionId, subject)
        if (!current()) throw new ResetError()
        if (saved.draftId !== shown.draftId || saved.held.length !== transferIds.length ||
          (shown.heldAfterDelivery && shown.submittedActionId !== saved.submittedActionId) ||
          saved.held.some((file, i) => file.transfer_id !== transferIds[i]) ||
          (saved.revision !== null && saved.revision !== shown.revision)) throw new Error(CHANGED_BEFORE_REMOVE)
        return {
          ...shown, revision: saved.revision, discardPending: saved.discardPending, discardUnknown: saved.discardUnknown
        }
      }
      if (!reading) {
        try {
          await marked.draftEnd(subject, sessionId, press)
          if (!current()) throw new ResetError()
          return true
        } catch (failure) {
          if (!current()) throw new ResetError()
          if (leavesOutcomeUnknown({ code: failureCode(failure) ?? '', retry: failureRetry(failure) })) {
            unconfirmed = true
            setShown({ ...shown, discardPending: true })
            const saved = await refresh()
            if (saved.discardPending) setShown(saved)
            throw failure
          }
          if (failureCode(failure) !== 'DRAFT_CONFLICT') throw failure
          reading = true
        }
      }
      const recovery = needsCheck(shown)
      let result
      try {
        result = await marked.draftRead(subject, sessionId, press)
      } catch (failure) {
        if (recovery) {
          const saved = await refresh()
          if (needsCheck(saved)) setShown(saved)
        }
        throw failure
      }
      if (!current()) throw new ResetError()
      if (result === null) return true
      const list = checkedReview(result, shown.draftId)
      let local = recovery ? await refresh() : shown
      if (recovery && local.discardPending) throw new Error(CHANGED_BEFORE_REMOVE)
      if (recovery && !local.heldAfterDelivery) {
        const sameFiles = list.files.length === transferIds.length && list.files.every((file, i) => file.key === transferIds[i])
        if (!sameFiles && shown.revision === list.expected.revision) throw new Error(CHANGED_BEFORE_REMOVE)
        if (local.revision !== null && local.revision === list.expected.revision && sameFiles) {
          setShown({ ...local, newerReview: false })
          setDecision(null)
          return false
        }
        if (local.revision !== null) {
          // A definite refusal can leave the phone's older revision untouched.
          if (local.discardUnknown || BigInt(list.expected.revision) <= BigInt(local.revision)) {
            throw new Error(CHANGED_BEFORE_REMOVE)
          }
          local = { ...local, newerReview: true }
        }
      }
      if (recovery) setShown(local)
      if (refusedClear) {
        // The host kept its draft and refused this Clear: Remove from phone stays the way off the phone.
        local = { ...local, clearRefused: true }
        setShown(local)
      }
      // A refused Clear can return exactly the list the person just reviewed.
      if (typeof action === 'object' && expected.revision === list.expected.revision &&
        expected.transferIds.length === list.files.length &&
        list.files.every((file, index) => file.key === expected.transferIds[index])) {
        setDecision(null)
        setRefused({ choice: action, local })
        return false
      }
      next = { ...list, current, local, key, serial: ++serial.current }
      return false
    }).then((gone) => {
      if (gone === null) {
        if (key !== null) removed.current.delete(key)
        if (action === 'local' && current()) say(CHANGED_BEFORE_REMOVE, 'danger')
        return
      }
      for (const each of gone) removed.current.add(each)
      if (gone.length) changeFiles((items) => items.filter((item) => !gone.includes(item.localId)))
      if (current()) {
        setDecision(null)
        remember(null, null)
        if (action === 'local') say(removedWords(shown.discardPending || shown.discardUnknown, promptWaits))
      }
    }).catch((failure: unknown) => {
      if (key !== null) removed.current.delete(key)
      if (isReset(failure) || !current()) return
      setDecision(null)
      if (unconfirmed) {
        say('Lost answer to Clear. Check the draft files.', 'danger')
        return
      }
      if (action === 'local' || (failureCode(failure) === 'DRAFT_CONFLICT' && !needsCheck(shown))) {
        void uploads.reconcile(sessionId)
      }
      if (failureCode(failure) === 'RESOURCE_UNAVAILABLE' && failureWords(failure) === UPDATE_THE_HOST_TO_END_A_DRAFT) {
        say(UPDATE_THE_HOST_TO_END_A_DRAFT, 'danger')
      } else if (reading) {
        if (shown.discardPending && failureCode(failure) === 'OUTCOME_UNKNOWN' && failureWords(failure) === DISCARD_PENDING) {
          say('Clear is unconfirmed. Reconnect to the computer and check again.', 'danger')
        } else {
          say(needsClearCheck(shown) ? 'Could not confirm Clear. Check again later.' : 'Could not check the draft files.', 'danger')
        }
      } else {
        const fallback = action === 'local'
          ? 'Could not remove the draft from this phone.'
          : row ? `${row.name} was not removed.` : 'The draft files were not removed.'
        say(wordsOf(failure) || fallback, 'danger')
      }
    }).finally(() => {
      pending.current = false
      setChecking(false)
      // The sheet needs an enabled Back button when it first moves focus.
      if (next && current()) setDecision(next)
    })
  }, [account, active, changeFiles, cycle, files, found, holdAction, nameSession, openings, port, promptWaits, remember, removed, rows, say, sessionId, shown, uploads])

  const remove = useCallback(
    (key: string) => {
      const row = uploads.snapshot().get(key)
      if (cycle !== uploads.cycle || row?.phase.kind !== rows.get(key)?.phase.kind) return
      if (!row && !unlisted && !uploads.ready(sessionId) &&
        files.some((file) => file.localId === key && file.upload === 'uploaded')) return
      if (row?.phase.kind === 'bound') {
        actOnDraft(key, 'remove')
        return
      }
      removed.current.add(key)
      uploads.forget(key)
      changeFiles((current) => current.filter((each) => each.localId !== key))
    },
    [actOnDraft, changeFiles, cycle, files, removed, rows, sessionId, unlisted, uploads]
  )

  const checkRequired = visible && needsCheck(shown)
  const interrupted = visible && shown.revision === null && !checkRequired
  const known = visible && !checkRequired && shown.revision !== null && /^(0|[1-9]\d{0,19})$/.test(shown.revision) &&
    BigInt(shown.revision) < 18446744073709551615n
    ? { draftId: shown.draftId, revision: shown.revision }
    : null
  const identity = (row: UploadRow | undefined) => row && [row.key, row.phase.kind, row.handle?.transfer_id]
  return {
    removal: {
      target: JSON.stringify([
        sessionId, active, cycle, visible ? shown : null,
        files.map((file) => [file.localId, file.transferId, identity(rows.get(file.localId))]),
        found.map(identity)
      ]),
      owner: () => JSON.stringify([account.changes, uploads.cycle, openings.tokenOf(sessionId)])
    },
    rows, found, send, cancel, add, remove, remember, shown: known, interrupted, unlisted, review,
    checking: checking || offered !== decision || settling > 0,
    submittedActionId: visible ? shown.submittedActionId : null,
    original: visible ? shown.original : null,
    heldAfterDelivery: visible && shown.heldAfterDelivery,
    checkNotes, settleApplied,
    checkRequired,
    checkTarget: visible && (checkRequired || interrupted)
      ? JSON.stringify([shown, files.map((file) => file.transferId), found.map((row) => row.handle?.transfer_id)]) : null,
    discardPending: visible && shown.discardPending,
    discardUnknown: visible && shown.discardUnknown,
    checkDraft: () => {
      const first = [...files.map((file) => rows.get(file.localId)), ...found]
        .find((row) => row?.phase.kind === 'bound' && row.sessionId === sessionId)
      actOnDraft(first?.key ?? null, 'read')
    },
    // The draft's own state and the prompts tied to it decide this: no receipt, review or host answer is needed.
    // A prompt that named the draft and that the host did not perform leaves the host's copy in place: the kept record
    // names its marker only after a later read, and a settled prompt leaves no marker at all.
    canRemove: visible && (tied.length > 0 || checkRequired || interrupted || shown.submittedActionId !== null ||
      shown.heldAfterDelivery || shown.discardPending || shown.discardUnknown || shown.clearRefused),
    removeFromPhone: () => {
      const first = [...files.map((file) => rows.get(file.localId)), ...found]
        .find((row) => row?.phase.kind === 'bound' && row.sessionId === sessionId)
      actOnDraft(first?.key ?? null, 'local')
    },
    confirmClear: () => { if (review && review === offered) actOnDraft(review.key, review) },
    dismissReview: () => { if (offered) setDecision(null) }
  }
}
