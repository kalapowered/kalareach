/**
 * An approval that the reviewed table of strong answers names, for the specs of the phone's answer sheet
 * that need the pair (the refusal and the one answer that allows this request): the request that the
 * harness raises is not one the table names, so it draws every answer alike and no pair. The host's own
 * record of the request first says it is the table's package at its method, with its four answers.
 */

import { readFileSync } from 'node:fs'

import type { Page } from '@playwright/test'

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

interface Entry {
  readonly digest: string
  readonly name: string
  readonly version: string
  readonly methods: Readonly<Record<string, unknown>>
}

/** The table's own entry for the bundled Codex package, so that an upgrade moves one file. */
const CODEX = ((): Entry => {
  const text = readFileSync(new URL('../src/mobile/approval-emphasis/answers.json', import.meta.url), 'utf8')
  const found = (JSON.parse(text) as { readonly packages: readonly Entry[] }).packages.find(
    (each) => each.name === 'codex' && each.version === '0.4.0'
  )
  if (found === undefined) throw new Error('the table has no entry for codex 0.4.0')
  return found
})()
const METHOD = Object.keys(CODEX.methods)[0] ?? ''

/** The answers the Codex package offers, in the order it offers them. */
const OFFERED = [
  { option_id: 'accept', label: 'Allow once' },
  { option_id: 'accept-for-session', label: 'Allow for this session' },
  { option_id: 'decline', label: 'Decline' },
  { option_id: 'decline-and-stop', label: 'Decline and stop' }
]

/** A package that the table does not hold. */
const OTHER_DIGEST = `${'B'.repeat(42)}A`

/**
 * Has the host say, of the pending approval that the sheet holds, that its package moved to one that the
 * table does not hold, and has the page read it again: the same answers then stand all alike, with no pair.
 */
export async function moveTheRequestOutOfTheTable(page: Page): Promise<void> {
  await page.evaluate(
    ({ session, digest }) => {
      const host = window.krTestHost
      const first = host?.records
        .agentOf(session)
        .resources.find((each) => each.kind === 'approval' && each.state === 'pending')
      if (host === undefined || first === undefined) throw new Error('the session holds no approval')
      const record = host.records.inspect({
        subject: { session_id: session, application_instance_id: first.application_instance_id },
        resource_id: first.resource_id
      })
      record.decoding.package_digest = digest
      document.dispatchEvent(new Event('visibilitychange'))
    },
    { session: SESSION_MAIN, digest: OTHER_DIGEST }
  )
}

/** Has the host say that the pending approval is the table's package at its method, with its four answers. */
export async function nameTheRequest(page: Page): Promise<void> {
  await page.locator('[data-attention^="attention.pending_approval"]').first().waitFor()
  await page.evaluate(
    ({ session, digest, method, decisions }) => {
      const host = window.krTestHost
      const first = host?.records
        .agentOf(session)
        .resources.find((each) => each.kind === 'approval' && each.state === 'pending')
      if (host === undefined || first === undefined) throw new Error('the session holds no approval')
      // What comes back is the host's own record of the request: it is changed in place.
      const record = host.records.inspect({
        subject: { session_id: session, application_instance_id: first.application_instance_id },
        resource_id: first.resource_id
      })
      record.decoding.package_digest = digest
      record.decoding.method = method
      record.decoding.projection.decisions = decisions.map((each) => ({ ...each }))
    },
    { session: SESSION_MAIN, digest: CODEX.digest, method: METHOD, decisions: OFFERED }
  )
}
