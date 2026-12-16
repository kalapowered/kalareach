import { expect, it, vi } from 'vitest'
import { portUnderMark, stampedPort } from '../src/host/stamped'
import { tauriPort } from '../src/host/tauri'

const sent = vi.hoisted(() => [] as unknown[])
function invoke(command: string, args: unknown) {
  sent.push([command, args])
  return Promise.resolve(null)
}
vi.mock('@tauri-apps/api/core', () => ({ invoke, Channel: class {} }))
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn() }))

it('passes the local offer only on the explicit phone decision under the original account', async () => {
  const sessionId = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
  const subject = { sessionId, sessionEpoch: '1' }
  const expected = {
    draftId: '8a7b6c50-22bb-4c3d-8e4f-000000000009',
    revision: '9007199254740995',
    transferIds: ['8a7b6c50-22bb-4c3d-8e4f-000000000003', '8a7b6c50-22bb-4c3d-8e4f-000000000001']
  }
  const localRelease = '8a7b6c50-22bb-4c3d-8e4f-000000000015'
  const opening = 'the-reviewed-opening'
  let mark = 'aa'
  const port = stampedPort(tauriPort(), () => mark)
  const pressed = portUnderMark(port, mark)
  mark = 'bb'
  const press = { opening, expected }
  await pressed.draftEnd(subject, sessionId, press)
  await pressed.draftRead(subject, sessionId, press)
  await pressed.draftEnd(subject, sessionId, { ...press, localRelease })
  const args = { sessionId, subject, expected, opening, mark: 'aa' }
  const wire: unknown = JSON.parse(JSON.stringify(sent))
  expect(wire).toStrictEqual([
    ['draft_end', args], ['draft_read', args], ['draft_end', { ...args, localRelease }]
  ])
})
