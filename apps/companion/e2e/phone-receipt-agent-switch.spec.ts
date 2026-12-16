import { expect, test, type Page } from './page-errors'
import { screenshotPath } from './evidence'

const sent = 'Check the attached report.'
const later = 'Keep my separate follow-up.'
const wait = { timeout: 15_000 }

function snapshot(page: Page, session: string) {
  return page.evaluate(id => {
    const host = window.krTestHost!
    return {
      session: host.standings.tokenOf(id), opens: host.standings.opens.length, leaves: host.standings.leaves.length,
      notes: host.drafts.all().filter(row => row.sessionId === id).map(row => ({
        id: row.id, text: row.text, agent: row.applicationInstanceId, binding: row.agentBindingRevision
      })),
      moves: host.drafts.calls.filter(row => row.kind === 'retarget').length,
      prompts: host.promptParams, queued: host.queuedParams.length, submissions: host.submissions, interrupts: host.interrupts,
      reads: [...host.readActions], copy: host.pairedUploads.kept(id), edits: host.pairedUploads.texts.map(row => row.text),
      clears: host.pairedUploads.ended.length, launches: host.launches.length, starts: host.shortcutPresses.length,
      terminalInputs: host.terminalViews.flatMap(view => view.inputs).length
    }
  }, session)
}

test.use({ hasTouch: true, reducedMotion: 'reduce', actionTimeout: 10_000 })

test('an old paired receipt settles only its own note across a change of agent in Chat', async ({ page, browserName }) => {
  test.setTimeout(75_000)
  const surface = browserName === 'webkit' ? 'ios' : 'android'
  await page.setViewportSize(surface === 'ios' ? { width: 390, height: 844 } : { width: 360, height: 800 })
  await page.goto('/harness.html?surface=' + surface)
  await expect(page.locator('.m-shell')).toBeVisible()
  const { session, first } = await page.evaluate(() => {
    if (!window.krTestHost || '__TAURI_INTERNALS__' in window) throw new Error('Expected the scripted host')
    const host = window.krTestHost
    host.reachAsPhone({ rights: ['session.view', 'agent.prompt', 'files.upload', 'terminal.input'] })
    const id = host.addShellSession()
    host.offerAgents(2)
    host.setForeground(id, 'Claude Code')
    const agent = host.records.restartAgent(id)
    host.records.bindPlugin(id, 'kalareach/claude-code')
    host.records.setTerminalCommands(id, 'listed')
    host.pairedUploads.keep(id, {
      transfer_id: '8a7b6c50-22bb-4c3d-8e4f-000000000801', environment_id: '3f1a2c40-11aa-4b2c-9d3e-000000000001',
      original_file_name: 'report.pdf', byte_len: '1024', content_digest: 'a'.repeat(43), session_id: id,
      declared_media_type: 'application/pdf', presented_as_image: false, preview: null,
      published_at_ms: '1', expires_at_ms: '4102444800000', submitted: false
    })
    document.dispatchEvent(new Event('visibilitychange'))
    return { session: id, first: { agent, binding: host.records.agentOf(id).binding.binding_revision } }
  })
  await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: 'Sessions', exact: true }).tap()
  await page.locator(`button.pl-row[data-session="${session}"]`).tap()
  const field = page.getByRole('textbox', { name: 'Message this session' })
  const send = page.getByRole('button', { name: 'Send', exact: true })
  const move = page.getByRole('button', { name: 'Move draft here' })
  const check = page.getByRole('button', { name: 'Check again', exact: true })
  const heading = page.getByTestId('palette-commands-heading')
  const capture = (stage: string) => page.screenshot({ path: screenshotPath('held-switch-' + browserName + '-' + stage) })
  await expect(page.getByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
  await expect(heading).toHaveText('Claude Code commands', wait)
  await expect(page.getByTestId('upload-line')).toHaveText('Added to this draft')
  await field.fill(sent)
  await expect.poll(async () => (await snapshot(page, session)).notes, wait).toMatchObject([{ ...first, text: sent }])
  const initial = await snapshot(page, session)
  expect(initial.copy.draftId).toBeTruthy()
  expect(initial.session).toBeTruthy()
  const held = await page.evaluateHandle(() => {
    const host = window.krTestHost!
    return { reply: host.holdMutation(), receipt: host.holdSendsAsReceived() }
  })
  await send.tap()
  await expect.poll(() => held.evaluate(h => h.reply.count), wait).toBe(1)
  const original = await snapshot(page, session)
  const action = original.copy.submittedActionId
  if (!action) throw new Error('No paired submission marker')
  expect(original.notes).toEqual(initial.notes)
  expect(original.prompts).toMatchObject([{
    draft_id: initial.copy.draftId, text: null,
    target: { subject: { session_id: session, application_instance_id: first.agent }, binding_revision: first.binding }
  }])
  await field.fill(later)
  await expect.poll(async () => (await snapshot(page, session)).notes, wait).toMatchObject([
    initial.notes[0], { ...first, text: later }
  ])
  const independent = (await snapshot(page, session)).notes[1]
  expect(independent.id).not.toBe(initial.notes[0].id)
  await held.evaluate(h => { h.reply.release() })
  await expect(check).toBeEnabled(wait)
  await expect.poll(async () => (await snapshot(page, session)).reads, wait).toContain(action)
  const unchanged = async () => {
    const state = await snapshot(page, session)
    expect(state).toMatchObject({
      opens: 1, leaves: 0, session: initial.session, moves: 0, terminalInputs: 0, submissions: 1, queued: 0,
      interrupts: 0, launches: 0, starts: 0, clears: 0, edits: [sent]
    })
    expect(state.prompts).toEqual(original.prompts)
    expect(new Set(state.reads)).toEqual(new Set([action]))
    return state
  }
  expect((await unchanged()).notes).toEqual([initial.notes[0], independent])
  await expect(send).toBeDisabled()
  await capture('pending')

  // The old agent exits. Only the scripted foreground changes. No shortcut is pressed.
  await page.evaluate(({ id, old }) => {
    const host = window.krTestHost!
    const listed = host.records.sessionAgents.bind(host.records)
    host.records.sessionAgents = key => {
      const value = listed(key)
      if (key !== id || !value.instances.instances.some(row => row.application_instance_id === old)) return value
      return { ...value, instances: {
        sequence: String(Number(value.instances.sequence) + 1),
        instances: value.instances.instances.map(row => row.application_instance_id === old
          ? { ...row, ended_at: String(Number(row.started_at) + 1000) } : row)
      } }
    }
    host.setForeground(id, null)
  }, { id: session, old: first.agent })
  const shortcuts = page.getByRole('group', { name: 'Terminal shortcuts' })
  await expect(shortcuts.getByRole('button')).toHaveText(['Try Claude Code', 'Try Codex CLI'], wait)
  await expect(heading).toHaveCount(0)
  await expect(field).toHaveCount(0)
  const shell = await unchanged()
  expect(shell.notes).toEqual([initial.notes[0], independent])
  expect(shell.copy).toEqual(original.copy)
  await capture('shell')

  const replacement = await page.evaluate(id => {
    const host = window.krTestHost!
    const next = host.records.restartAgent(id)
    host.records.bindPlugin(id, 'kalareach/codex')
    host.records.setTerminalCommands(id, 'listed')
    host.setForeground(id, 'Codex CLI')
    return next
  }, session)
  expect(replacement).not.toBe(first.agent)
  await expect(heading).toHaveText('Codex CLI commands', wait)
  await expect(shortcuts).toHaveCount(0)
  await expect(field).toHaveValue(later, wait)
  await expect(send).toBeDisabled()
  await expect(move).toBeVisible(wait)
  await expect(check).toBeEnabled(wait)
  const pending = await unchanged()
  expect(pending.notes).toEqual([initial.notes[0], independent])
  expect(pending.copy).toEqual(original.copy)
  await capture('replacement')

  // Only the original prompt has an outstanding receipt. The normal reader checks it.
  expect(await held.evaluate(h => h.receipt.count)).toBe(1)
  await held.evaluate(h => {
    h.receipt.settle()
    document.dispatchEvent(new Event('visibilitychange'))
  })
  await held.dispose()
  await expect.poll(async () => (await snapshot(page, session)).reads.length, wait).toBeGreaterThan(pending.reads.length)
  await expect.poll(async () => (await snapshot(page, session)).notes, wait).toEqual([independent])
  await expect(page.getByTestId('m-upload')).toHaveCount(0, wait)
  await expect(check).toHaveCount(0, wait)
  await expect(field).toHaveValue(later)
  await expect(send).toBeDisabled()
  await expect(move).toBeEnabled(wait)
  await expect(heading).toHaveText('Codex CLI commands')
  await capture('applied')
  const final = await unchanged()
  expect(final.notes).toEqual([independent])
  expect(final.copy).toMatchObject({ made: false, draftId: null, submittedActionId: null, attachments: [] })
  console.log('SWITCH8652', JSON.stringify({
    browserName, action, first, replacement, before: pending.notes, after: final.notes, opens: final.opens,
    leaves: final.leaves, submissions: final.submissions, moves: final.moves, launches: final.launches,
    inputs: final.terminalInputs, queued: final.queued, reads: final.reads, clears: final.clears
  }))
})
