/**
 * The composer's attach choices stand in a sheet that its attach control opens, and a closed sheet holds
 * none of them: a case that reaches a choice, or the file field behind it, opens the sheet first.
 */

import { fireEvent, screen } from '@testing-library/react'

/** The attach control, once the composer is drawn. */
export function attachControl(): Promise<HTMLElement> {
  return screen.findByRole('button', { name: 'Attach a photo or file' })
}

/** The attach choices, with the sheet opened if it is shut. Call it once the composer is drawn. */
export function attachChoices(): HTMLElement {
  const toggle = screen.getByRole('button', { name: 'Attach a photo or file' })
  if (toggle.getAttribute('aria-expanded') !== 'true') fireEvent.click(toggle)
  return screen.getByRole('group', { name: 'Add an attachment', hidden: true })
}

/** The file field that takes any file, with the sheet opened if it is shut. */
export function anyFileInput(): HTMLInputElement {
  const group = attachChoices()
  const input = [...(group.parentElement?.querySelectorAll<HTMLInputElement>('input[type="file"]') ?? [])].find(
    (each) => each.getAttribute('accept') === '*/*'
  )
  if (input === undefined) throw new Error('no file input')
  return input
}
