/**
 * What the stand-in host says of the account's computers: a signed-in account lists none until a
 * case says otherwise, and a remove takes a row out of what the next read gives.
 */

import { describe, expect, it } from 'vitest'

import { fakeHost } from '../src/host/fake'
import type { AccountView, ListedComputer } from '../src/model/account'

const SIGNED_IN: AccountView = {
  state: 'signed_in',
  email: 'sam@example.com',
  name: null,
  usage_readable: true,
  machines_readable: true,
  generation: 'grant-7',
  mark: 'an-account-mark',
  outcome: null
}

function row(reference: string): ListedComputer {
  return { reference, platform: 'Linux', mark: '90c1-77aa-02ee-5d13', here: false, listed_at_ms: 0 }
}

describe('the stand-in host and the account’s computers', () => {
  it('answers an empty list of the account’s own sign-in while signed in, and signed out otherwise', async () => {
    const { port, controls } = fakeHost()
    expect(await port.accountMachines()).toEqual({ state: 'signed_out' })
    controls.account.set(SIGNED_IN)
    expect(await port.accountMachines()).toEqual({ state: 'listed', generation: 'grant-7', rows: [] })
    await port.accountSignOut()
    expect(await port.accountMachines()).toEqual({ state: 'signed_out' })
  })

  it('answers no scope to a signed-in account that may not read the list, until a case says otherwise', async () => {
    const { port, controls } = fakeHost()
    controls.account.set({ ...SIGNED_IN, machines_readable: false })
    expect(await port.accountMachines()).toEqual({ state: 'no_scope' })
    controls.account.setMachines({ state: 'could_not_read' })
    expect(await port.accountMachines()).toEqual({ state: 'could_not_read' })
  })

  it('answers what a case set, whatever the account', async () => {
    const { port, controls } = fakeHost()
    controls.account.set(SIGNED_IN)
    controls.account.setMachines({ state: 'not_offered' })
    expect(await port.accountMachines()).toEqual({ state: 'not_offered' })
  })

  it('answers not listed to a remove of a reference it does not hold, and removes nothing', async () => {
    const { port, controls } = fakeHost()
    controls.account.set(SIGNED_IN)
    expect(await port.accountMachineRemove('nothing')).toEqual({ state: 'not_listed' })
    controls.account.setMachines({ state: 'listed', generation: 'grant-7', rows: [row('one')] })
    expect(await port.accountMachineRemove('another')).toEqual({ state: 'not_listed' })
    expect(controls.account.machineRemovals).toEqual(['nothing', 'another'])
    expect(await port.accountMachines()).toEqual({ state: 'listed', generation: 'grant-7', rows: [row('one')] })
  })

  it('takes a row out of the next read when its remove answers removed, and no other', async () => {
    const { port, controls } = fakeHost()
    controls.account.set(SIGNED_IN)
    controls.account.setMachines({ state: 'listed', generation: 'grant-7', rows: [row('one'), row('two')] })
    expect(await port.accountMachineRemove('one')).toEqual({ state: 'removed' })
    expect(await port.accountMachines()).toEqual({ state: 'listed', generation: 'grant-7', rows: [row('two')] })
    controls.account.setRemoval({ state: 'failed' })
    expect(await port.accountMachineRemove('two')).toEqual({ state: 'failed' })
    expect(await port.accountMachines()).toEqual({ state: 'listed', generation: 'grant-7', rows: [row('two')] })
  })

  it('takes the row out when a held remove is answered removed', async () => {
    const { port, controls } = fakeHost()
    controls.account.set(SIGNED_IN)
    controls.account.setMachines({ state: 'listed', generation: 'grant-7', rows: [row('one')] })
    controls.account.holdRemoval()
    const removing = port.accountMachineRemove('one')
    expect(await port.accountMachines()).toEqual({ state: 'listed', generation: 'grant-7', rows: [row('one')] })
    controls.account.answerRemoval(0, { state: 'removed' })
    expect(await removing).toEqual({ state: 'removed' })
    expect(await port.accountMachines()).toEqual({ state: 'listed', generation: 'grant-7', rows: [] })
  })
})
