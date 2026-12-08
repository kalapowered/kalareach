/**
 * Opens a session from the list the way a person does, and goes to its conversation.
 *
 * A session opened from the list shows its terminal first unless its agent was read before the screen
 * was drawn, so a case that works in the conversation takes the tab that is always there.
 */

import { screen } from '@testing-library/react'
import type { UserEvent } from '@testing-library/user-event'

/** Taps the row whose name matches `row`, then the Conversation tab of the screen it opens. */
export async function openRow(person: UserEvent, row: RegExp = /Session 1/): Promise<void> {
  await person.click(await screen.findByRole('button', { name: row }))
  await person.click(await screen.findByRole('tab', { name: 'Conversation' }))
}
