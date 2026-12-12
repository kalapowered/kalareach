import type { ReactNode } from 'react'
import type { OutputPage, OutputRepaint } from '../model/output'

export interface Versions {
  readonly all: boolean
  readonly expanded: readonly Pick<OutputRepaint, 'key' | 'lastKey'>[]
}

/** Both lists are in byte order. One shared return identifies the same line even when
 * the oldest and newest pages both change. Store no text or references to past pages. */
export function matchVersions(choice: Versions, runs: readonly OutputRepaint[] | null): Versions {
  const prior = choice.expanded
  if (prior.length === 0 || runs === null) return choice
  let index = 0
  const expanded = []
  for (const { key, lastKey } of runs) {
    while (index < prior.length && BigInt(prior[index].lastKey) < BigInt(key)) index += 1
    if (index === prior.length) break
    if (BigInt(prior[index].key) <= BigInt(lastKey)) {
      expanded.push({ key, lastKey })
      index += 1
    }
  }
  if (expanded.length === prior.length && expanded.every(({ key, lastKey }, i) =>
    key === prior[i].key && lastKey === prior[i].lastKey
  )) return choice
  return { ...choice, expanded }
}

/** Owned by one opening. A switch to Chat or Terminal unmounts the output pane. */
export function outputVersions(key: string) {
  let saved: Versions = { all: false, expanded: [] }
  return {
    key,
    read: () => saved,
    save: (choice: Versions) => { saved = choice },
    fill: { requests: 0, over: false, failed: false, begun: false, under: undefined as string | undefined }
  }
}

/**
 * Split pages only at disclosure boundaries. Each fragment keeps its distance from the
 * page end so a mark survives a change of mode or a change to the first partial line.
 */
export function VersionText({ pages, texts, runs, expanded, all, toggle }: {
  readonly pages: readonly OutputPage[]
  readonly texts: readonly string[]
  readonly runs: readonly OutputRepaint[]
  readonly expanded: ReadonlySet<string>
  readonly all: boolean
  readonly toggle: (key: string, button: HTMLButtonElement) => void
}): ReactNode {
  let offset = 0
  let index = 0
  return pages.map(({ from }, page) => {
    const text = texts[page]
    const end = offset + text.length
    const parts: ReactNode[] = []
    let at = offset
    while (at < end) {
      const run = runs[index]
      const inside = run !== undefined && at >= run.start
      const open = inside && expanded.has(run.key)
      if (!all && inside && at === run.start) {
        parts.push(
          <button
            type="button"
            key={run.key}
            className="output-reveal"
            aria-expanded={open}
            aria-label={`${open ? 'Hide' : 'Show'} ${run.count - 1} earlier versions`}
            onClick={(event) => { toggle(run.key, event.currentTarget) }}
          >
            {open ? 'Hide' : 'Show'} {run.count - 1}<span className="output-full"> earlier versions</span>
          </button>
        )
      }
      const next = Math.min(end, run === undefined ? end : inside ? run.last : run.start)
      const hidden = !all && inside && !open
      parts.push(
        <span
          key={`text-${end - next}`}
          data-after={end - next}
          data-version={inside ? run.key : undefined}
          data-hidden={hidden ? next - at : undefined}
        >
          {hidden ? null : text.slice(at - offset, next - offset)}
        </span>
      )
      at = next
      if (inside && at === run.last) index += 1
    }
    offset = end
    return <span key={from} data-from={from}>{parts}</span>
  })
}
