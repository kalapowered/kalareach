import type { DraftReview, PromptDraft } from '../../host/port'

/** The host's current list is only for the next explicit Clear, never for a prompt. */
export interface ClearReview {
  readonly expected: PromptDraft
  readonly files: readonly { readonly key: string; readonly name: string; readonly byteLen: number }[]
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
