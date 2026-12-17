import { expect, it } from 'vitest'

import { releaseFits, type ClearReview } from '../../src/mobile/model/draft-review'

const a = '8a7b6c50-22bb-4c3d-8e4f-000000000801'
const b = '8a7b6c50-22bb-4c3d-8e4f-000000000802'
const draftId = '8a7b6c50-22bb-4c3d-8e4f-000000000009'
const file = (key: string) => ({ key, name: `${key}.pdf`, byteLen: 1 })
const review = (revision: string, keys: readonly string[]): ClearReview => ({
  expected: { draftId, revision, transferIds: keys }, files: keys.map(file)
})
const pressed = (revision: string, transferIds: readonly string[]) => ({ draftId, revision, transferIds })

it('offers the removal of a copy at a known revision only for its own list', () => {
  const host = review('4', [a, b])
  expect(releaseFits({ revision: '4', transferIds: [a, b] }, host, pressed('4', [a, b]))).toBe(true)
  expect(releaseFits({ revision: '4', transferIds: [a] }, host, pressed('4', [a, b]))).toBe(false)
  expect(releaseFits({ revision: '3', transferIds: [a, b] }, host, pressed('4', [a, b]))).toBe(false)
  expect(releaseFits({ revision: '4', transferIds: [b, a] }, host, pressed('4', [a, b]))).toBe(false)
})

it('offers the removal of a copy at an unknown revision for the host list that holds every file of the copy', () => {
  const host = review('4', [a, b])
  expect(releaseFits({ revision: null, transferIds: [a] }, host, pressed('4', [a, b]))).toBe(true)
  expect(releaseFits({ revision: null, transferIds: [b] }, host, pressed('4', [a, b]))).toBe(true)
  expect(releaseFits({ revision: null, transferIds: [a, b] }, host, pressed('4', [a, b]))).toBe(true)
  // A file that the host does not list would be dropped without the host keeping it.
  expect(releaseFits({ revision: null, transferIds: [a] }, review('4', [b]), pressed('4', [b]))).toBe(false)
})

it('never offers the removal for a list other than the one that was reviewed and pressed', () => {
  const host = review('4', [a, b])
  expect(releaseFits({ revision: null, transferIds: [a] }, host, pressed('3', [a, b]))).toBe(false)
  expect(releaseFits({ revision: null, transferIds: [a] }, host, pressed('4', [a]))).toBe(false)
  expect(releaseFits({ revision: null, transferIds: [a] }, host, pressed('4', [b, a]))).toBe(false)
  // A known revision that differs from the host's is not an unknown one.
  expect(releaseFits({ revision: '3', transferIds: [a] }, host, pressed('4', [a, b]))).toBe(false)
})
