import type { ReactNode } from 'react'
import type { OutputPage, OutputRepaint } from '../model/output'

export interface Versions {
  readonly all: boolean
  readonly expanded: ReadonlySet<string>
}

/** Owned by one opening. A switch to Chat or Terminal unmounts the output pane. */
export function outputVersions(key: string) {
  let saved: Versions = { all: false, expanded: new Set() }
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
export function VersionText({ pages, texts, runs, expanded, toggle }: {
  readonly pages: readonly OutputPage[]
  readonly texts: readonly string[]
  readonly runs: readonly OutputRepaint[]
  readonly expanded: ReadonlySet<string>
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
      if (inside && at === run.start) {
        parts.push(
          <button
            type="button"
            key={run.key}
            className="output-reveal"
            aria-expanded={open}
            onClick={(event) => { toggle(run.key, event.currentTarget) }}
          >
            {open ? 'Hide' : 'Show'} {run.count - 1} earlier versions
          </button>
        )
      }
      const next = Math.min(end, run === undefined ? end : inside ? run.last : run.start)
      const hidden = inside && !open
      parts.push(
        <span key={`text-${end - next}`} data-after={end - next} data-hidden={hidden ? next - at : undefined}>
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
