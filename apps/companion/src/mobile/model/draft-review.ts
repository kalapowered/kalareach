import type { DraftReview, PromptDraft, ShownDraft } from '../../host/port'

/** The host's current list is only for the next explicit Clear, never for a prompt. */
export interface ClearReview {
  readonly expected: PromptDraft
  readonly files: readonly { readonly key: string; readonly name: string; readonly byteLen: number }[]
}

/**
 * Whether the native offer to remove the phone's copy is for the list that the person reviewed and
 * pressed. A copy at a known revision is offered only for its own list. A copy at an unknown revision
 * (a refusal ended while the host listed other files) is offered for the host's list, and only when
 * every file the phone holds is on it: the removal then drops nothing that the host does not keep.
 */
export function releaseFits(
  phone: { readonly revision: string | null; readonly transferIds: readonly string[] },
  review: ClearReview,
  pressed: ShownDraft
): boolean {
  const keys = review.files.map((file) => file.key)
  const same = (ids: readonly string[]) => ids.length === keys.length && ids.every((id, i) => id === keys[i])
  if (pressed.revision !== review.expected.revision || !same(pressed.transferIds)) return false
  if (phone.revision === review.expected.revision) return same(phone.transferIds)
  return phone.revision === null && phone.transferIds.every((id) => keys.includes(id))
}

export function checkedReview(read: DraftReview, draftId: string): ClearReview {
  const invalid = () => new Error('Could not check the draft files.')
  if (
    !read || read.draftId !== draftId || typeof read.revision !== 'string' ||
    !/^(0|[1-9]\d{0,19})$/.test(read.revision) || BigInt(read.revision) > 18446744073709551615n ||
    !Array.isArray(read.attachments) || read.attachments.length > 4096
  ) throw invalid()

  const ids = new Set<string>()
  const files = read.attachments.map((item: DraftReview['attachments'][number]) => {
    const handle = item?.handle
    if (!handle) throw invalid()
    const { transfer_id: key, original_file_name: name, byte_len: size } = handle
    if (
      typeof key !== 'string' || !key.trim() || ids.has(key) ||
      typeof name !== 'string' || !name.trim() ||
      typeof size !== 'string' || !/^(0|[1-9]\d{0,19})$/.test(size) || !Number.isSafeInteger(Number(size))
    ) throw invalid()
    ids.add(key)
    return { key, name, byteLen: Number(size) }
  })
  return { expected: { draftId, revision: read.revision, transferIds: [...ids] }, files }
}
