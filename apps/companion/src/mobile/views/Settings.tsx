/**
 * The phone's settings: one sheet, opened from the control at the top right of every screen.
 *
 * Settings are not a destination. A person changing how the application looks has not left what
 * they were doing, so they open as a sheet over whatever is there, which stays behind them, running
 * and keeping its draft. The sheet is the desktop's: it follows the finger, can be caught and thrown
 * away, and fades where the person asks for less motion.
 *
 * It holds what a person changes: notifications, appearance, a way to the computers and one row for
 * the account. What they seldom need is under Advanced, closed until they open it.
 */

import { useState, type ReactNode } from 'react'

import { useApp } from '../../app/state'
import { useAccount } from '../../components/AccountPanel'
import { BACK_LAYER, useBackItem } from '../../components/back-stack'
import { Button, Sheet, ThemeChooser } from '../../components/ui'
import type { Surface } from '../platform'
import { minimumTarget } from '../platform'
import {
  AdvancedGroup,
  AdvancedPageBody,
  PAGE_TITLES,
  type AdvancedPage
} from '../settings/advanced'
import { NotificationsGroup } from '../settings/notifications'
import { Group, PressRow } from '../settings/rows'

/** The settings sheet: shown while `open`, and asks to be closed by any of the ways a sheet closes. */
export function MobileSettings({
  open,
  surface,
  onClose,
  onOpenComputers,
  onOpenAccount
}: {
  readonly open: boolean
  readonly surface: Surface
  readonly onClose: () => void
  /** Goes to the Computers place, which closes the sheet. */
  readonly onOpenComputers: () => void
  /** Goes to the account page, which closes the sheet. */
  readonly onOpenAccount: () => void
}): ReactNode {
  const { port } = useApp()
  const account = useAccount(port)
  const [page, setPage] = useState<AdvancedPage | null>(null)
  const [advancedOpen, setAdvancedOpen] = useState(false)

  // Each time the sheet opens it opens on its first page, with Advanced closed.
  const [wasOpen, setWasOpen] = useState(open)
  if (open !== wasOpen) {
    setWasOpen(open)
    if (open) {
      setPage(null)
      setAdvancedOpen(false)
    }
  }

  // A page inside the settings is above the sheet: a Back returns to the settings' first page, as the
  // page's own `Settings` control does, and the next one closes the sheet.
  useBackItem(BACK_LAYER.settingsPage, open && page !== null, () => {
    setPage(null)
  })

  const view = account.view
  const signedIn = view?.state === 'signed_in' ? view : null
  const accountTitle = signedIn === null ? 'Sign in' : (signedIn.name ?? signedIn.email ?? 'Signed in')
  const accountDetail = signedIn !== null && signedIn.name !== null ? (signedIn.email ?? undefined) : undefined

  return (
    <Sheet
      open={open}
      title={page === null ? 'Settings' : PAGE_TITLES[page]}
      closeLabel="Close settings"
      layer={BACK_LAYER.settings}
      onClose={onClose}
    >
      {page === null ? (
        <div className="ms-page" data-testid="settings-content">
          <NotificationsGroup surface={surface} />
          <Group title="Appearance">
            <div className="ms-form">
              <ThemeChooser port={port} />
            </div>
          </Group>
          <Group>
            <PressRow
              surface={surface}
              title="Computers"
              testId="settings-computers"
              onPress={onOpenComputers}
            />
          </Group>
          <Group title="Account">
            <PressRow
              surface={surface}
              title={accountTitle}
              detail={accountDetail}
              testId="settings-account"
              onPress={onOpenAccount}
            />
          </Group>
          <AdvancedGroup
            surface={surface}
            open={advancedOpen}
            onToggle={() => {
              setAdvancedOpen((now) => !now)
            }}
            onOpenPage={setPage}
          />
        </div>
      ) : (
        <div className="ms-page">
          <Button
            tone="quiet"
            data-testid="settings-back"
            style={{ minBlockSize: minimumTarget(surface), alignSelf: 'flex-start' }}
            onClick={() => {
              setPage(null)
            }}
          >
            Settings
          </Button>
          <AdvancedPageBody page={page} surface={surface} />
        </div>
      )}
    </Sheet>
  )
}
