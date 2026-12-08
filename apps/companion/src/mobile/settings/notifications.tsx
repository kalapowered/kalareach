/**
 * The notifications of this phone, as one choice for every paired computer: on or off, and whether
 * a notification shows what needs the person. The phone keeps a setting for each computer; this
 * group sets them together, and the Computers place keeps each one's own.
 */

import type { ReactNode } from 'react'

import { useApp } from '../../app/state'
import { failureMessage } from '../../host/port'
import { Switch } from '../../components/ui'
import { useNotifications } from '../model/push'
import type { Surface } from '../platform'
import { ControlRow, Group, PressRow } from './rows'

/** The notifications group, or nothing where this device has none to turn on. */
export function NotificationsGroup({ surface }: { readonly surface: Surface }): ReactNode {
  const { say } = useApp()
  const { view, enable, setPreviews, openSettings } = useNotifications()
  if (view === null || !view.available) return null

  const hosts = view.hosts
  const on = hosts.some((host) => host.state === 'on' || host.state === 'working')
  const previews = hosts.length > 0 && hosts.every((host) => host.previews)
  const stopped = hosts.find((host) => host.state === 'needs_attention')

  const tell = (failure: unknown): void => {
    say(failureMessage(failure), 'danger')
  }
  const turn = (next: boolean): void => {
    // Turning them off is the system's to do: this application can only ask for them.
    if (!next) {
      openSettings().catch(tell)
      return
    }
    for (const host of hosts) {
      if (host.state !== 'on') enable(host.reference).catch(tell)
    }
  }

  return (
    <Group title="Notifications">
      <ControlRow
        surface={surface}
        title="Tell me when an agent needs me"
        detail={stopped?.words ?? (on ? "Turn off in the phone's Settings" : undefined)}
        testId="settings-notifications"
      >
        <Switch checked={on} label="Tell me when an agent needs me" disabled={hosts.length === 0} onChange={turn} />
      </ControlRow>
      <ControlRow surface={surface} title="Show previews" testId="settings-previews">
        <Switch
          checked={previews}
          label="Show previews"
          disabled={!on}
          onChange={(next) => {
            for (const host of hosts) setPreviews(host.reference, next).catch(tell)
          }}
        />
      </ControlRow>
      {stopped?.settings === true ? (
        <PressRow
          surface={surface}
          title="Open Settings"
          testId="settings-notifications-system"
          onPress={() => {
            openSettings().catch(tell)
          }}
        />
      ) : null}
    </Group>
  )
}
