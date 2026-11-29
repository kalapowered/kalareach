/**
 * How a capability record becomes a state a person reads.
 *
 * These are the rules that decide what somebody is told about their own machine, so they are
 * tested on their own rather than through a screen: an answer that says "ready" where nothing was
 * established is the failure this whole flow exists to avoid.
 */

import { describe, expect, it } from 'vitest'

import type { CapabilityRecord } from '@kalareach/protocol'

import {
  capabilityLabel,
  checkedAt,
  displayState,
  EVIDENCE_LABEL,
  momentOf,
  STATE_LABEL,
  stateMeaning,
  tally,
  tallyLine,
  type DisplayState
} from '../src/setup/states'
import { categoriesFor, CEILING, coreCategories, featureCategories } from '../src/setup/permissions'

function record(
  capability: string,
  state: CapabilityRecord['state'],
  evidence: CapabilityRecord['evidence_source'] = 'disclosed_probe'
): CapabilityRecord {
  return {
    capability,
    version: '1',
    subject: {
      environment_id: 'e-1',
      desktop_session_id: 'd-1',
      session_id: null,
      application: null,
      terminal: null
    },
    revision: '4',
    state,
    evidence_source: evidence,
    identity: {
      binary: '/usr/sbin/screencapture',
      version: '1 bytes, digest 0',
      package: null,
      schema: null,
      profile: 'desktop_bound'
    },
    invalidation: ['binary_identity', 'os_permission', 'desktop_generation', 'worker_profile'],
    disabled_reason: null,
    observed_at_ms: '1763000000000'
  }
}

const NOT_OFFERED = { grantWasOffered: false } as const

/** The moment a result is dated with in the cases that read its sentence. */
const AT = '14:02'

describe('the state one capability is shown as', () => {
  // KR-REQ-11.17: a result a check produced is shown as that result, with its time, and a
  // question put to the platform is shown as what the platform says.
  it('calls a performed operation passed and a platform answer ready', () => {
    const states: Record<CapabilityRecord['state'], DisplayState> = {
      qualified_available: 'passed',
      permission_required: 'permission_required',
      missing_installation: 'not_installed',
      // A tool that ran and cannot do it is that result, not a desktop that is missing.
      incompatible: 'incompatible',
      // A check that performed the operation and got nowhere is not a desktop that is missing.
      temporarily_unavailable: 'not_established',
      not_tested: 'not_checked'
    }
    for (const [reported, shown] of Object.entries(states)) {
      const result = displayState(record('desktop.screen_capture', reported as CapabilityRecord['state']), NOT_OFFERED)
      expect(result).toBe(shown)
    }
    // The same states from a question put to the platform are not the result of any check.
    expect(
      displayState(
        record('desktop.application_launch', 'qualified_available', 'platform_query'),
        NOT_OFFERED
      )
    ).toBe('ready')
    expect(
      displayState(record('desktop.screen_capture', 'incompatible', 'platform_query'), NOT_OFFERED)
    ).toBe('desktop_unavailable')
    // The same state from a question put to the platform is the desktop being unavailable.
    expect(
      displayState(
        record('desktop.screen_capture', 'temporarily_unavailable', 'platform_query'),
        NOT_OFFERED
      )
    ).toBe('desktop_unavailable')
  })

  it('never upgrades an answer the host did not establish', () => {
    for (const reported of ['not_tested', 'temporarily_unavailable', 'permission_required'] as const) {
      const shown = displayState(record('desktop.screen_capture', reported), NOT_OFFERED)
      expect(shown).not.toBe('ready')
      expect(shown).not.toBe('passed')
    }
  })

  // KR-REQ-23.56: `restart_required` is a typed state of the setup assistant, worked out from two
  // readings of one capability (the host's `permission_required`, read again after the grant was
  // offered), and not a result the host reports and not an error spelling.
  it('asks for a restart once the grant was given and the answer did not change', () => {
    const waiting = record('desktop.screen_capture', 'permission_required')
    expect(displayState(waiting, { grantWasOffered: true })).toBe('restart_required')
    const meaning = stateMeaning('restart_required', 'disclosed_probe', 'macos', 'desktop.screen_capture', AT)
    expect(meaning).toMatch(/start a new session and run the checks again/i)
    // A new grant may reach a running process only when it starts: the sentence does not say it
    // always does, because the system does not document that it does.
    expect(meaning).toMatch(/may give a new grant/)
  })

  // KR-REQ-11.17: a visit to the settings pane does not take the date off the refusal. The record
  // is the one the host still holds, so the advice says when that refusal was found; an answer that
  // no check produced has no time to keep.
  it('keeps the time of the refusal beside the advice to restart', () => {
    const probed = stateMeaning('restart_required', 'disclosed_probe', 'macos', 'desktop.screen_capture', AT)
    expect(probed).toMatch(
      /^macOS refused it at 14:02\. You have been to every settings pane behind this and the answer has not moved\./
    )
    expect(probed).toMatch(/start a new session and run the checks again/i)
    const asked = stateMeaning('restart_required', 'platform_query', 'macos', 'desktop.screen_capture', AT)
    expect(asked).not.toMatch(/14:02/)
    expect(asked).toMatch(/^You have been to every settings pane/)
  })

  // KR-REQ-11.17: every result a check produced is dated, so a person who reads it an hour later
  // reads when it was found and never that it holds now.
  it('dates each result a check produced, and no answer nothing produced', () => {
    const at = (state: DisplayState) =>
      stateMeaning(state, 'disclosed_probe', 'macos', 'desktop.screen_capture', AT)
    expect(at('passed')).toMatch(/did the thing and it worked at 14:02\./)
    expect(at('permission_required')).toMatch(/macOS refused it at 14:02\. The grant is yours to give\./)
    expect(at('not_established')).toMatch(/did not get far enough at 14:02 to establish anything/)
    // It names what was tried and what could not do it, and the label says the same in few words.
    expect(at('incompatible')).toMatch(
      /tried to take a screen image at 14:02 and the installed tool cannot do it/
    )
    expect(STATE_LABEL.incompatible).toBe('Tool cannot do it')
    expect(
      stateMeaning('permission_required', 'disclosed_probe', 'linux', 'desktop.authorised_file_read', AT)
    ).toMatch(/refused it at 14:02/)
    // An answer from the platform has no time, and says the host holds no result of a check for it:
    // after a withdrawal a check may well have run, so "nothing has done it" would be untrue.
    const platform = stateMeaning('ready', 'platform_query', 'macos', 'desktop.application_launch', AT)
    expect(platform).toMatch(/This host holds no result of a check for it\./)
    expect(platform).not.toMatch(/Nothing has done it/)
    expect(platform).not.toMatch(/14:02/)
    expect(
      stateMeaning('desktop_unavailable', 'platform_query', 'macos', 'desktop.screen_capture', AT)
    ).toMatch(/no desktop/)
  })

  it('says a check that has not run is a host holding no result, not that nothing was ever done', () => {
    // After a withdrawal the platform's answer stands in for a result the host no longer holds,
    // so "nothing has done this yet" would be untrue.
    const meaning = stateMeaning('not_checked', 'not_probed', 'macos', 'desktop.screen_capture', AT)
    expect(meaning).toMatch(/holds no result of a check for it/)
    expect(meaning).toMatch(/nothing is known about it either way/)
    expect(meaning).not.toMatch(/Nothing has done this yet/)
  })

  it('does not ask for a restart once the operation works', () => {
    const working = record('desktop.screen_capture', 'qualified_available')
    expect(displayState(working, { grantWasOffered: true })).toBe('passed')
  })

  it('shows a capability by what it lets a person do', () => {
    expect(capabilityLabel('desktop.screen_capture')).toBe('Take a screen image')
    expect(capabilityLabel('desktop.authorised_file_read')).toBe('Read a file you authorised')
    // A capability this build has no name for is shown as the host named it rather than hidden.
    expect(capabilityLabel('desktop.something_new')).toBe('desktop.something_new')
  })

  it('has a label for every state it can produce', () => {
    for (const state of Object.keys(STATE_LABEL) as DisplayState[]) {
      expect(STATE_LABEL[state]).toBeTruthy()
      expect(stateMeaning(state, 'disclosed_probe', 'macos', 'desktop.screen_capture', AT)).toBeTruthy()
      expect(stateMeaning(state, 'platform_query', 'macos', 'desktop.screen_capture', AT)).toBeTruthy()
    }
  })
})

// KR-REQ-11.17: the time is the reader's own clock, and the date comes first only when the day is
// not today's.
describe('the moment a result is dated with', () => {
  // 14:02 UTC on 26 November 2026, read in UTC.
  const found = String(Date.UTC(2026, 10, 26, 14, 2, 30))
  const sameDay = Date.UTC(2026, 10, 26, 20, 0, 0)
  const nextDay = Date.UTC(2026, 10, 27, 9, 0, 0)

  it('is the time alone on the day it was found', () => {
    expect(momentOf(found, sameDay, 'UTC')).toBe('14:02')
  })

  it('has the date first on any other day', () => {
    expect(momentOf(found, nextDay, 'UTC')).toBe('26 Nov 14:02')
  })

  it('goes by the reader’s own day, not by the host’s', () => {
    // 23:30 UTC is already the next day, 00:30, where the clock is an hour ahead.
    const late = String(Date.UTC(2026, 10, 26, 23, 30, 0))
    expect(momentOf(late, Date.UTC(2026, 10, 26, 23, 45, 0), 'Europe/Berlin')).toBe('00:30')
    expect(momentOf(late, Date.UTC(2026, 10, 26, 21, 0, 0), 'Europe/Berlin')).toBe('27 Nov 00:30')
  })

  // Not "a moment ago": that reads as a result from just now, which a time nobody can read is not.
  it('says the time cannot be shown where the host gave no time that can be read', () => {
    expect(momentOf(null, sameDay, 'UTC')).toBe('a time that cannot be shown')
    expect(momentOf('not a number', sameDay, 'UTC')).toBe('a time that cannot be shown')
  })
})

// KR-REQ-11.17: every retained result a view lists carries the time its check ran, in one line
// that each view takes from here, and an answer no check produced carries none.
describe('the time a listed result is dated with', () => {
  // The record's own time is 02:13:20 UTC on 13 November 2025.
  const sameDay = Date.UTC(2025, 10, 13, 12, 0, 0)
  const nextDay = Date.UTC(2025, 10, 14, 9, 0, 0)

  it('says when the check ran, for a result a check produced', () => {
    const found = record('desktop.screen_capture', 'qualified_available')
    expect(checkedAt(found, sameDay, 'UTC')).toBe('Checked at 02:13')
    expect(checkedAt(found, nextDay, 'UTC')).toBe('Checked at 13 Nov 02:13')
  })

  it('dates a refusal, a result that got nowhere and a tool that cannot do it as it dates a pass', () => {
    for (const state of ['permission_required', 'temporarily_unavailable', 'incompatible'] as const) {
      expect(checkedAt(record('desktop.screen_capture', state), sameDay, 'UTC')).toBe('Checked at 02:13')
    }
  })

  it('says nothing for an answer that no check produced', () => {
    for (const evidence of ['platform_query', 'not_probed', 'signed_compatibility_record'] as const) {
      expect(checkedAt(record('desktop.screen_capture', 'qualified_available', evidence), sameDay, 'UTC')).toBeNull()
    }
  })

  it('says the time cannot be shown where the host gave a time that is not one', () => {
    const undated = { ...record('desktop.screen_capture', 'qualified_available'), observed_at_ms: 'never' }
    expect(checkedAt(undated, sameDay, 'UTC')).toBe('Checked at a time that cannot be shown')
  })
})

describe('what an answer that no check produced says it was established by', () => {
  it('says the host holds no result, not that nothing was ever run', () => {
    expect(EVIDENCE_LABEL.not_probed).toMatch(/holds no/)
    expect(EVIDENCE_LABEL.not_probed).not.toMatch(/nothing has been run/i)
  })
})

describe('what the progress line counts', () => {
  it('counts an established answer and never an unchecked one', () => {
    // A passed result counts as done as a ready answer does: the new state moves nothing in the
    // count, and a tool that ran and cannot do it is not counted as done. It is not counted as
    // unchecked either: a check ran and gave a result, so only the one record that holds none is.
    const counted = tally(
      [
        record('desktop.application_launch', 'qualified_available'),
        record('desktop.screen_capture', 'permission_required'),
        record('desktop.input_injection', 'not_tested', 'not_probed'),
        record('desktop.display_server', 'qualified_available', 'platform_query'),
        record('desktop.accessibility', 'incompatible')
      ],
      NOT_OFFERED
    )
    expect(counted).toEqual({ ready: 2, waiting: 1, unchecked: 1, total: 5 })
    // "Ready or passed", the two words the cards use: the system's own answer is counted under its
    // own name, and only a check's result is a passing one.
    expect(tallyLine(counted)).toBe('2 of 5 ready or passed · 1 waiting on you · 1 not checked')
  })

  // The third part of the line is the capabilities the host holds no result of a check for. A
  // result that a check produced, or the platform's own no, is a result, so it is never counted
  // there: the line would say the host holds no result where it holds one.
  it('counts as not checked only a capability the host holds no result for', () => {
    const counted = tally(
      [
        record('desktop.accessibility', 'incompatible'),
        record('desktop.screen_capture', 'temporarily_unavailable'),
        record('desktop.display_server', 'temporarily_unavailable', 'platform_query'),
        record('desktop.application_launch', 'missing_installation'),
        record('desktop.input_injection', 'not_tested', 'not_probed')
      ],
      NOT_OFFERED
    )
    expect(counted).toEqual({ ready: 0, waiting: 0, unchecked: 1, total: 5 })
    expect(tallyLine(counted)).toBe('0 of 5 ready or passed · 1 not checked')
    const resulted = tally(
      [
        record('desktop.accessibility', 'incompatible'),
        record('desktop.screen_capture', 'temporarily_unavailable'),
        record('desktop.display_server', 'temporarily_unavailable', 'platform_query'),
        record('desktop.application_launch', 'missing_installation')
      ],
      NOT_OFFERED
    )
    expect(resulted).toEqual({ ready: 0, waiting: 0, unchecked: 0, total: 4 })
    expect(tallyLine(resulted)).toBe('0 of 4 ready or passed')
  })

  it('never reports everything done on a machine where nothing was established', () => {
    const counted = tally(
      [
        record('desktop.screen_capture', 'not_tested', 'not_probed'),
        record('desktop.input_injection', 'not_tested', 'not_probed')
      ],
      NOT_OFFERED
    )
    expect(counted.ready).toBe(0)
    expect(tallyLine(counted)).toBe('0 of 2 ready or passed · 2 not checked')
  })
})

describe('the macOS permission categories', () => {
  it('keeps the four separate and says Full Disk Access is not a substitute', () => {
    const core = coreCategories().map((category) => category.name)
    expect(core).toEqual([
      'Accessibility',
      'Screen & System Audio Recording',
      'Full Disk Access',
      'Automation'
    ])
    const fullDisk = coreCategories().find((category) => category.pane === 'full_disk_access')
    expect(fullDisk?.caveat).toMatch(/does not stand in for the others/i)
    expect(fullDisk?.caveat).toMatch(/still cannot/i)
  })

  it('keeps the feature categories out of the four', () => {
    const features = featureCategories().map((category) => category.onlyFor)
    expect(features).toEqual(['voice', 'reaching this desktop from elsewhere'])
  })

  it('says a permission cannot be enabled from here and why a check has to perform the operation', () => {
    expect(CEILING).toMatch(/cannot grant/i)
    expect(CEILING).toMatch(/the switch is yours/i)
    expect(CEILING).toMatch(/doing the thing the permission guards/i)
  })

  it('knows which grants stand behind one capability', () => {
    expect(categoriesFor('desktop.screen_capture').map((each) => each.name)).toEqual([
      'Screen & System Audio Recording'
    ])
    expect(categoriesFor('desktop.input_injection').map((each) => each.name)).toEqual([
      'Accessibility',
      'Automation'
    ])
    expect(categoriesFor('desktop.display_server')).toEqual([])
  })
})
