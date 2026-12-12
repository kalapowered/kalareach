/**
 * What `follow` does with a read's answer, a read's failure and the changes heard around the read. A
 * change heard before the read began never drops the read's answer or its failure, and a change heard
 * after the read began always does. A failure to register has no read: it is let go once a change was
 * heard.
 *
 * Each case drives the registration, the changes and the read by hand and records what `follow`
 * showed and what it reported as failed.
 */

import { describe, expect, it } from 'vitest'

import { follow } from '../src/host/port'

/** Lets the registration of the listener and the read that follows it begin and answer. */
async function settle(): Promise<void> {
  await new Promise((resolve) => setTimeout(resolve, 0))
}

/** A registration that completes at once. */
function registered(): Promise<() => void> {
  return Promise.resolve(() => undefined)
}

/** What `follow` showed and what it reported as failed, with the function that stops it. */
interface Followed {
  readonly shown: string[]
  readonly failures: unknown[]
  readonly stop: () => void
}

function followed(
  listen: (listener: (value: string) => void) => Promise<() => void>,
  read: () => Promise<string>
): Followed {
  const shown: string[] = []
  const failures: unknown[] = []
  const stop = follow<string>(
    listen,
    read,
    (value) => {
      shown.push(value)
    },
    (failure) => {
      failures.push(failure)
    }
  )
  return { shown, failures, stop }
}

/** A source whose read is held until the case answers or refuses it, and whose changes the case sends. */
function heldSource() {
  let listener: ((value: string) => void) | null = null
  let answer!: (value: string) => void
  let refuse!: (failure: unknown) => void
  const held = new Promise<string>((resolve, reject) => {
    answer = resolve
    refuse = reject
  })
  return {
    listen: (next: (value: string) => void): Promise<() => void> => {
      listener = next
      return registered()
    },
    read: (): Promise<string> => held,
    change: (value: string): void => {
      listener?.(value)
    },
    answer,
    refuse
  }
}

const REFUSED = new Error('could not read')

describe('follow, with the read and the changes around it', () => {
  it('shows the read where a change was heard before the read began', async () => {
    const run = followed(
      (listener) => {
        // A registration that completes late: a change reaches the listener before the read begins.
        listener('older')
        return registered()
      },
      () => Promise.resolve('newer')
    )
    await settle()
    expect(run.shown, 'the older change is shown, and the read stands over it').toEqual(['older', 'newer'])
    expect(run.failures).toEqual([])
    run.stop()
  })

  it('lets the read go where a change was heard after the read began', async () => {
    const source = heldSource()
    const run = followed(source.listen, source.read)
    await settle()
    // The read began with what the source held then, and answers after the change.
    source.change('newer')
    source.answer('older')
    await settle()
    expect(run.shown, 'the change stands over the older read').toEqual(['newer'])
    expect(run.failures).toEqual([])
    run.stop()
  })

  it('reports the failure of the read where a change was heard before the read began', async () => {
    const run = followed(
      (listener) => {
        listener('older')
        return registered()
      },
      () => Promise.reject(REFUSED)
    )
    await settle()
    expect(run.shown).toEqual(['older'])
    expect(run.failures, 'the failure of a read that began after the change is reported').toEqual([REFUSED])
    run.stop()
  })

  it('lets the failure of the read go where a change was heard after the read began', async () => {
    const source = heldSource()
    const run = followed(source.listen, source.read)
    await settle()
    source.change('newer')
    source.refuse(REFUSED)
    await settle()
    expect(run.shown).toEqual(['newer'])
    expect(run.failures, 'the change is newer than the failed read, and is what stands').toEqual([])
    run.stop()
  })

  it('reports a failure to register where no change was heard', async () => {
    const run = followed(
      () => Promise.reject(REFUSED),
      () => Promise.resolve('read')
    )
    await settle()
    expect(run.failures).toEqual([REFUSED])
    expect(run.shown).toEqual([])
    run.stop()
  })

  it('lets a failure to register go where a change was heard', async () => {
    const run = followed(
      (listener) => {
        listener('older')
        return Promise.reject(REFUSED)
      },
      () => Promise.resolve('read')
    )
    await settle()
    expect(run.shown).toEqual(['older'])
    expect(run.failures).toEqual([])
    run.stop()
  })
})
