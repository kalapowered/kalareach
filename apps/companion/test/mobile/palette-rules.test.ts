/**
 * What the conversation of a session says where no agent runs: the palette of agent starts, the lines that
 * stand for it, and what an empty conversation says.
 *
 * The palette is the conversation's copy of the launch surface: one start for each offer, and where none can
 * be pressed now the surface's own reason, in the words that the launch surface already has. A start can be
 * pressed where its press can bring control with it.
 */

import { describe, expect, it } from 'vitest'

import recorded from '../../../../fixtures/shell-launch/answers.json'
import type { LaunchSurfaceReading } from '../../src/host/port'
import { offersFound, SURFACE_WORDS, UNVERIFIED_WORDS, type LaunchOffers } from '../../src/model/launch'
import type { TerminalCommandsReading } from '../../src/model/terminal-commands'
import {
  commandsWords,
  emptyWordsOf,
  IN_TERMINAL_WORDS,
  NO_CONVERSATION_WORDS,
  NO_LIVE_SCREEN_WORDS,
  NO_MESSAGES_WORDS,
  NO_OFFER_WORDS,
  NOT_FOUND_WORDS,
  NOT_READ_WORDS,
  paletteOf,
  READING_WORDS,
  SHOWS_TERMINAL_WORDS,
  UNLISTED_WORDS,
  unmadeWords,
  type PaletteInput
} from '../../src/mobile/session/palette-rules'

/** A reading the host recorded, with the agents it offers cut to `count` and the input another way where given. */
function reading(
  name: keyof typeof recorded,
  { count, input }: { readonly count?: number; readonly input?: 'free' | 'held_elsewhere' | 'withheld' } = {}
): LaunchSurfaceReading {
  const surface = structuredClone(recorded[name]) as unknown as { offers: unknown[]; input: string }
  if (count !== undefined) surface.offers = surface.offers.slice(0, count)
  if (input !== undefined) surface.input = input
  return { state: 'served', foreground: 0, contact: '00000000-0000-4000-8000-000000000001', surface } as unknown as LaunchSurfaceReading
}

/** A session with no agent, settled, with its launch surface read: what the palette is drawn from. */
const NO_AGENT: PaletteInput = {
  settled: true,
  over: false,
  liveScreen: true,
  bound: false,
  served: 'absent',
  reading: reading('free_no_fence', { count: 2 }),
  unread: null,
  holdsRight: true,
  connected: true,
  unreadHost: null,
  terminalCommands: null,
  agentName: null,
  notFound: []
}

/** What the host's read of an agent's terminal commands gave, for a bound agent whose conversation is served. */
function said(
  state: TerminalCommandsReading['state'],
  commands: TerminalCommandsReading['commands'] = []
): TerminalCommandsReading {
  return { state, commands, revision: '4' }
}

const COMPACT = { name: 'compact', summary: 'Shorten the conversation so far' }
const REVIEW = { name: 'review', summary: 'Review the current change set' }

/** A bound agent whose conversation is served: what the foot of the conversation says of its commands. */
const BOUND: PaletteInput = { ...NO_AGENT, bound: true, served: 'served', reading: null }

describe("the palette of a bound agent's own commands", () => {
  it('lists_the_commands_the_package_declares_under_the_agents_name_with_the_act_that_shows_the_terminal', () => {
    expect(
      paletteOf({ ...BOUND, terminalCommands: said('listed', [COMPACT, REVIEW]), agentName: 'Claude Code' })
    ).toEqual({ kind: 'commands', heading: 'Claude Code commands', commands: [COMPACT, REVIEW], act: true })
  })

  it('says_commands_alone_where_the_page_has_no_name_for_the_agent', () => {
    expect(paletteOf({ ...BOUND, terminalCommands: said('listed', [COMPACT]) })).toMatchObject({
      kind: 'commands',
      heading: 'Commands'
    })
  })

  it('lists_the_commands_and_offers_no_act_where_the_share_does_not_hold_the_live_screen', () => {
    expect(paletteOf({ ...BOUND, liveScreen: false, terminalCommands: said('listed', [COMPACT]) })).toMatchObject({
      kind: 'commands',
      commands: [COMPACT],
      act: false
    })
  })

  it('says_one_line_for_a_version_that_is_not_listed_with_the_act_that_shows_the_terminal', () => {
    expect(paletteOf({ ...BOUND, terminalCommands: said('build_not_qualified') })).toEqual({
      kind: 'unlisted',
      act: true
    })
    expect(paletteOf({ ...BOUND, liveScreen: false, terminalCommands: said('build_not_qualified') })).toEqual({
      kind: 'unlisted',
      act: false
    })
    expect(UNLISTED_WORDS).toBe('This version has no command list, so use Terminal.')
  })

  it('draws_nothing_new_for_a_package_that_declares_none_or_a_read_that_gave_nothing', () => {
    expect(paletteOf({ ...BOUND, terminalCommands: said('none_declared') })).toEqual({ kind: 'none' })
    expect(paletteOf({ ...BOUND, terminalCommands: null })).toEqual({ kind: 'none' })
    expect(paletteOf({ ...BOUND, terminalCommands: said('listed') })).toEqual({ kind: 'none' })
  })

  it('hides_commands_until_the_opening_settles_and_after_it_ends', () => {
    const listed = said('listed', [COMPACT])
    expect(paletteOf({ ...BOUND, served: 'unknown', terminalCommands: listed })).toMatchObject({ kind: 'commands' })
    expect(paletteOf({ ...BOUND, over: true, terminalCommands: listed })).toEqual({ kind: 'none' })
    expect(paletteOf({ ...BOUND, settled: false, terminalCommands: listed })).toEqual({ kind: 'none' })
  })

  it('shows declared commands without conversation service', () => {
    const terminalCommands = said('listed', [COMPACT])
    for (const liveScreen of [true, false]) {
      const input: PaletteInput = { ...BOUND, served: 'absent', holdsRight: false, liveScreen, terminalCommands }
      expect(paletteOf(input)).toEqual({ kind: 'commands', heading: 'Commands', commands: [COMPACT], act: liveScreen })
    }
  })

  it('explains the unqualified build without conversation service', () => {
    for (const liveScreen of [true, false]) {
      const input: PaletteInput = { ...BOUND, served: 'absent', liveScreen, terminalCommands: said('build_not_qualified') }
      expect(paletteOf(input)).toEqual({ kind: 'unlisted', act: liveScreen })
    }
  })

  it('retains terminal guidance without a declaration or conversation', () => {
    const input: PaletteInput = { ...BOUND, served: 'absent', terminalCommands: said('none_declared') }
    expect(paletteOf(input)).toEqual({ kind: 'in-terminal' })
    expect(paletteOf({ ...input, liveScreen: false })).toEqual({ kind: 'reason', words: NO_LIVE_SCREEN_WORDS, act: false })
  })

  it('leaves_no_messages_to_show_where_it_is_true_beside_the_list_and_the_line', () => {
    for (const terminalCommands of [said('listed', [COMPACT]), said('build_not_qualified')]) {
      expect(
        emptyWordsOf({
          read: true,
          refused: false,
          over: false,
          settled: true,
          bound: true,
          palette: paletteOf({ ...BOUND, terminalCommands })
        })
      ).toBe(NO_MESSAGES_WORDS)
    }
  })

  it('says_nothing_of_a_command_that_runs_from_the_phone', () => {
    for (const words of [UNLISTED_WORDS, SHOWS_TERMINAL_WORDS, commandsWords('Claude Code'), commandsWords(null)]) {
      expect(words, 'the words that a person reads').not.toMatch(/\b(runs?|sends?|sent)\b/i)
    }
    expect(SHOWS_TERMINAL_WORDS).toBe('Shows Terminal')
  })
})

describe('the palette states of the conversation', () => {
  it('draws_nothing_while_the_opening_or_the_hosts_answer_is_not_settled', () => {
    expect(paletteOf({ ...NO_AGENT, settled: false })).toEqual({ kind: 'none' })
  })

  it('draws_no_start_for_a_session_that_ended_or_whose_opening_was_refused', () => {
    expect(paletteOf({ ...NO_AGENT, over: true })).toEqual({ kind: 'none' })
    expect(paletteOf({ ...NO_AGENT, over: true, settled: true, served: 'served' })).toEqual({ kind: 'none' })
  })

  it('waits_for_the_surface_without_saying_that_no_agent_runs', () => {
    expect(paletteOf({ ...NO_AGENT, reading: null })).toEqual({ kind: 'waiting' })
  })

  it('says_in_the_surfaces_words_that_it_could_not_be_read', () => {
    expect(paletteOf({ ...NO_AGENT, reading: null, unread: 'The host did not answer.' })).toEqual({
      kind: 'reason',
      words: SURFACE_WORDS.unread('The host did not answer.'),
      act: false
    })
  })

  it('draws_one_start_for_each_offer_of_the_host', () => {
    const state = paletteOf(NO_AGENT)
    expect(state.kind).toBe('starts')
    if (state.kind !== 'starts') return
    expect(state.offers).toHaveLength(2)
    expect(state.lit).toBe(true)
    expect(state.words).toBeNull()
  })

  it('says_the_one_line_where_the_host_offers_no_agent', () => {
    expect(paletteOf({ ...NO_AGENT, reading: reading('free_no_fence', { count: 0 }) })).toEqual({
      kind: 'no-offer',
      notFound: false
    })
    expect(NO_OFFER_WORDS).toBe('No terminal shortcuts for this session.')
  })

  it('draws_no_start_for_an_offer_whose_program_the_host_did_not_find_and_says_nothing_of_it_while_another_remains', () => {
    const state = paletteOf({ ...NO_AGENT, notFound: ['kalareach/codex'] })
    expect(state.kind).toBe('starts')
    if (state.kind !== 'starts') return
    expect(state.offers.map((offer) => offer.plugin_id)).toEqual(['kalareach/claude-code'])
    expect(state.lit).toBe(true)
    expect(state).not.toHaveProperty('missing')
  })

  it('says_nothing_of_the_hidden_offers_beside_any_reason_that_no_start_is_lit', () => {
    const held = reading('free_no_fence', { count: 2, input: 'held_elsewhere' })
    const unreachable = { ...NO_AGENT, reading: held, notFound: ['kalareach/codex'] }
    const stateOf = (input: PaletteInput) => {
      const state = paletteOf(input)
      if (state.kind !== 'starts') throw new Error(`expected starts, got ${state.kind}`)
      return state
    }
    expect(stateOf(unreachable).lit).toBe(false)
    expect(stateOf(unreachable).offers.map((offer) => offer.plugin_id)).toEqual(['kalareach/claude-code'])
    expect(stateOf({ ...unreachable, connected: false }).offers).toHaveLength(1)
    expect(stateOf({ ...unreachable, reading: reading('free_no_fence', { count: 2, input: 'withheld' }) }).offers).toHaveLength(1)
  })

  it('says_that_no_agent_was_found_where_every_program_is_missing', () => {
    const state = paletteOf({ ...NO_AGENT, notFound: ['kalareach/claude-code', 'kalareach/codex'] })
    expect(state).toEqual({ kind: 'no-offer', notFound: true })
  })

  it('hides_nothing_for_a_plugin_the_surface_does_not_offer', () => {
    const state = paletteOf({ ...NO_AGENT, notFound: ['kalareach/other'] })
    expect(state.kind).toBe('starts')
    if (state.kind !== 'starts') return
    expect(state.offers).toHaveLength(2)
  })

  it('takes_the_offers_that_are_drawn_from_the_one_function_that_leaves_out_those_with_no_program', () => {
    const { surface } = reading('free_no_fence', { count: 2 }) as unknown as { surface: { offers: LaunchOffers } }
    const { offers } = surface
    expect(offersFound(offers, [])).toBe(offers)
    expect(offersFound(offers, ['kalareach/codex']).map((offer) => offer.plugin_id)).toEqual(['kalareach/claude-code'])
    expect(offersFound(offers, ['kalareach/other'])).toEqual(offers)
    expect(offersFound(offers, ['kalareach/claude-code', 'kalareach/codex'])).toEqual([])
  })

  it('says_the_one_line_where_no_agent_was_found_with_the_one_way_out', () => {
    expect(NOT_FOUND_WORDS).toBe('No agent found. Installed one? Run kr in a terminal.')
  })

  it('says_the_surfaces_line_where_the_host_does_not_serve_the_read', () => {
    expect(paletteOf({ ...NO_AGENT, reading: { state: 'not_served' } })).toEqual({
      kind: 'reason',
      words: SURFACE_WORDS.notServed,
      act: false
    })
  })

  it('says_one_line_and_draws_no_start_where_the_share_does_not_hold_the_live_screen', () => {
    expect(paletteOf({ ...NO_AGENT, liveScreen: false })).toEqual({
      kind: 'reason',
      words: NO_LIVE_SCREEN_WORDS,
      act: false
    })
  })

  it('says_that_an_agent_shows_in_terminal_where_it_is_bound_and_no_conversation_is_served', () => {
    expect(paletteOf({ ...NO_AGENT, bound: true, served: 'absent' })).toEqual({ kind: 'in-terminal' })
    expect(IN_TERMINAL_WORDS).toBe('This agent shows in Terminal.')
  })

  it('claims_nothing_where_an_agent_is_bound_and_the_conversation_is_served_or_not_yet_known', () => {
    expect(paletteOf({ ...NO_AGENT, bound: true, served: 'served' })).toEqual({ kind: 'none' })
    expect(paletteOf({ ...NO_AGENT, bound: true, served: 'unknown' })).toEqual({ kind: 'none' })
  })

  it('draws_lit_starts_for_a_session_whose_agent_has_ended_after_a_served_conversation', () => {
    // Where the starts stand on the page is the stream's case (`session-pane.test.tsx`); the rule gives the starts.
    const state = paletteOf({ ...NO_AGENT, served: 'served', bound: false })
    expect(state).toMatchObject({ kind: 'starts', lit: true, words: null, act: false })
  })

  it('gives_no_share_line_and_no_palette_for_a_bound_agent_whose_conversation_is_served_or_not_yet_known', () => {
    for (const served of ['served', 'unknown'] as const) {
      expect(paletteOf({ ...NO_AGENT, bound: true, served, liveScreen: false })).toEqual({ kind: 'none' })
    }
    // So the empty conversation of that agent says its own line, which the share line would have hidden.
    expect(
      emptyWordsOf({
        read: true,
        refused: false,
        over: false,
        settled: true,
        bound: true,
        palette: paletteOf({ ...NO_AGENT, bound: true, served: 'served', liveScreen: false })
      })
    ).toBe(NO_MESSAGES_WORDS)
  })
})

describe('where a start can be pressed', () => {
  it('lights_the_starts_where_nobody_holds_the_input_and_the_prompt_is_verified', () => {
    const verified = reading('verified_held_here', { input: 'free' })
    expect(paletteOf({ ...NO_AGENT, reading: verified })).toMatchObject({ kind: 'starts', lit: true, words: null })
  })

  it('lights_the_starts_where_nobody_holds_the_input_and_no_fence_stands_yet', () => {
    expect(paletteOf({ ...NO_AGENT, reading: reading('free_no_fence') })).toMatchObject({ kind: 'starts', lit: true })
  })

  it('does_not_light_a_start_where_another_holds_the_input_and_names_the_holder_with_the_terminal_act', () => {
    const state = paletteOf({ ...NO_AGENT, reading: reading('verified_held_elsewhere') })
    expect(state).toMatchObject({ kind: 'starts', lit: false, words: SURFACE_WORDS.heldElsewhere, act: true })
  })

  it('does_not_light_a_start_where_another_holds_the_input_and_the_prompt_is_not_verified', () => {
    const held = reading('free_no_fence', { input: 'held_elsewhere' })
    expect(paletteOf({ ...NO_AGENT, reading: held })).toMatchObject({ kind: 'starts', lit: false })
  })

  it('does_not_light_a_start_where_the_input_is_withheld', () => {
    const withheld = reading('verified_held_elsewhere', { input: 'withheld' })
    expect(paletteOf({ ...NO_AGENT, reading: withheld })).toMatchObject({
      kind: 'starts',
      lit: false,
      words: SURFACE_WORDS.cannotStart,
      act: false
    })
  })

  it('says_that_a_device_with_no_right_to_type_can_look_and_not_start', () => {
    const state = paletteOf({ ...NO_AGENT, reading: reading('verified_held_here', { input: 'free' }), holdsRight: false })
    expect(state).toMatchObject({ kind: 'starts', lit: false, words: SURFACE_WORDS.cannotStart, act: false })
  })

  it('does_not_light_a_start_out_of_contact_and_says_so', () => {
    expect(paletteOf({ ...NO_AGENT, connected: false })).toMatchObject({
      kind: 'starts',
      lit: false,
      words: SURFACE_WORDS.notInContact
    })
  })

  it('says_the_contact_words_and_offers_no_act_out_of_contact_where_no_reading_stands', () => {
    const contact = { kind: 'reason', words: SURFACE_WORDS.notInContact, act: false }
    expect(paletteOf({ ...NO_AGENT, reading: null, connected: false })).toEqual(contact)
    expect(paletteOf({ ...NO_AGENT, reading: null, unread: 'The host did not answer.', connected: false })).toEqual(
      contact
    )
  })

  it('waits_and_says_nothing_of_the_contact_where_the_contact_is_not_known_yet_with_a_reading_or_without_one', () => {
    // Before the shell's first answer the contact is not known: it is not read as no contact.
    expect(paletteOf({ ...NO_AGENT, reading: null, connected: null })).toEqual({ kind: 'waiting' })
    expect(paletteOf({ ...NO_AGENT, reading: null, unread: 'The host did not answer.', connected: null })).toEqual({
      kind: 'reason',
      words: SURFACE_WORDS.unread('The host did not answer.'),
      act: false
    })
    // A reading stands: the same unknown contact waits too, with no contact words and no start lit, whatever the reading says.
    for (const stood of [NO_AGENT.reading, reading('verified_held_elsewhere'), reading('not_at_prompt')]) {
      expect(paletteOf({ ...NO_AGENT, reading: stood, connected: null }), 'the palette with a reading, contact not known').toEqual({
        kind: 'waiting'
      })
    }
  })

  it('says_the_contact_before_the_holder_and_offers_no_terminal_act_out_of_contact', () => {
    // An old reading that names a holder, or an editor reason with the terminal act, says neither out of contact:
    // the act could not reach the terminal.
    for (const old of [reading('verified_held_elsewhere'), reading('not_at_prompt')]) {
      expect(paletteOf({ ...NO_AGENT, reading: old, connected: false })).toMatchObject({
        kind: 'starts',
        lit: false,
        words: SURFACE_WORDS.notInContact,
        act: false
      })
    }
  })
})

describe('the surfaces own reason where no start can be made now', () => {
  it('gives_the_terminal_act_where_the_person_can_look_at_what_stands_at_the_prompt', () => {
    expect(paletteOf({ ...NO_AGENT, reading: reading('not_at_prompt') })).toMatchObject({
      kind: 'starts',
      lit: false,
      words: UNVERIFIED_WORDS.not_at_prompt,
      act: true
    })
  })

  it('gives_no_act_for_a_stock_shell_whose_instruction_the_surface_already_has', () => {
    expect(paletteOf({ ...NO_AGENT, reading: reading('stock_shell') })).toMatchObject({
      kind: 'starts',
      lit: false,
      words: UNVERIFIED_WORDS.stock_shell,
      act: false
    })
  })

  it('gives_no_act_for_a_reason_that_passes_by_itself', () => {
    // Nobody holds the input here, so the editor's own reason is the one that stands.
    expect(paletteOf({ ...NO_AGENT, reading: reading('launch_in_progress', { input: 'free' }) })).toMatchObject({
      kind: 'starts',
      lit: false,
      words: UNVERIFIED_WORDS.launch_in_progress,
      act: false
    })
  })

  it('tells_the_holder_before_the_editors_state_and_offers_the_terminal_act_with_it', () => {
    // The recorded reading says that another connection holds the input and that a launch is in progress.
    expect(paletteOf({ ...NO_AGENT, reading: reading('launch_in_progress') })).toMatchObject({
      kind: 'starts',
      lit: false,
      words: SURFACE_WORDS.heldElsewhere,
      act: true
    })
  })

  it('tells_the_share_without_the_live_screen_before_the_binding', () => {
    expect(paletteOf({ ...NO_AGENT, bound: true, served: 'absent', liveScreen: false })).toEqual({
      kind: 'reason',
      words: NO_LIVE_SCREEN_WORDS,
      act: false
    })
  })
})

describe('the words for a start that was armed and could not be made', () => {
  it('say_the_surfaces_reason', () => {
    expect(unmadeWords(reading('not_at_prompt'), true, true, false)).toBe(UNVERIFIED_WORDS.not_at_prompt)
    expect(unmadeWords(reading('verified_held_elsewhere'), true, true, false)).toBe(SURFACE_WORDS.heldElsewhere)
  })

  it('say_that_the_host_is_out_of_contact_before_any_other_reason', () => {
    expect(unmadeWords(reading('not_at_prompt'), true, false, false)).toBe(SURFACE_WORDS.notInContact)
  })

  it('say_the_one_line_where_the_host_offers_no_agent', () => {
    expect(unmadeWords(reading('free_no_fence', { count: 0 }), true, true, false)).toBe(NO_OFFER_WORDS)
  })

  it('say_that_the_prompt_was_not_checked_where_nothing_was_read', () => {
    expect(unmadeWords(null, true, true, false)).toBe(UNVERIFIED_WORDS.no_fence)
  })

  it('say_to_take_control_only_where_control_is_neither_being_taken_nor_held', () => {
    // Both readings whose reason is to take control: a free input before any fence, and a verified editor with a free input.
    for (const free of [reading('free_no_fence'), reading('verified_held_here', { input: 'free' })]) {
      expect(unmadeWords(free, true, true, false)).toBe(SURFACE_WORDS.takeControl)
      expect(unmadeWords(free, true, true, true)).toBeNull()
    }
  })

  it('keep_every_other_reason_where_control_is_being_taken_or_held', () => {
    expect(unmadeWords(reading('not_at_prompt'), true, true, true)).toBe(UNVERIFIED_WORDS.not_at_prompt)
    expect(unmadeWords(reading('verified_held_elsewhere'), true, true, true)).toBe(SURFACE_WORDS.heldElsewhere)
    expect(unmadeWords(reading('free_no_fence'), true, false, true)).toBe(SURFACE_WORDS.notInContact)
  })
})

describe('what an empty conversation says', () => {
  const EMPTY: Parameters<typeof emptyWordsOf>[0] = {
    read: true,
    refused: false,
    over: false,
    settled: true,
    bound: false,
    palette: { kind: 'none' }
  }

  it('says_it_is_being_read_before_the_first_answer', () => {
    expect(emptyWordsOf({ ...EMPTY, read: false })).toBe(READING_WORDS)
  })

  it('says_it_is_being_read_until_the_opening_settles_and_makes_no_claim_that_no_agent_runs', () => {
    expect(emptyWordsOf({ ...EMPTY, settled: false })).toBe(READING_WORDS)
  })

  it('says_nothing_where_the_conversation_was_read_and_only_the_palette_waits', () => {
    expect(emptyWordsOf({ ...EMPTY, palette: { kind: 'waiting' } })).toBeNull()
  })

  it('says_nothing_where_a_refusal_already_says_why', () => {
    expect(emptyWordsOf({ ...EMPTY, refused: true })).toBeNull()
  })

  it('leaves_it_to_the_palette_where_the_palette_says_its_own_line', () => {
    expect(emptyWordsOf({ ...EMPTY, palette: { kind: 'no-offer', notFound: false } })).toBeNull()
    expect(emptyWordsOf({ ...EMPTY, bound: true, palette: { kind: 'in-terminal' } })).toBeNull()
  })

  it('says_that_nothing_was_read_where_the_opening_is_over_and_the_read_never_came', () => {
    expect(emptyWordsOf({ ...EMPTY, read: false, over: true })).toBe(NOT_READ_WORDS)
  })

  it('says_there_are_no_messages_where_an_agent_is_bound_and_has_said_nothing', () => {
    expect(emptyWordsOf({ ...EMPTY, bound: true })).toBe(NO_MESSAGES_WORDS)
  })

  it('says_there_is_no_conversation_where_the_session_is_over_and_no_agent_is_bound', () => {
    expect(emptyWordsOf({ ...EMPTY, over: true })).toBe(NO_CONVERSATION_WORDS)
  })
})

it('keeps starts disabled when the host answered but the phone could not read its reply', () => {
  const unreadHost = 'Studio needs a KalaReach update.'
  const input = { ...NO_AGENT, connected: false, unreadHost }
  expect(paletteOf(input)).toMatchObject({ kind: 'starts', words: unreadHost, lit: false, act: false })
  expect(paletteOf({ ...input, reading: null })).toEqual({ kind: 'reason', words: unreadHost, act: false })
})
