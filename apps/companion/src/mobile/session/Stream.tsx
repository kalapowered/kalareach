/**
 * The conversation as the phone draws it: what the agent has said, one row for each item, under the
 * pane that scrolls them. The pane, its scroll position and its link hooks belong to the session's
 * screen; this draws what is inside it.
 */

import { useMemo, type ReactNode } from 'react'

import { Banner } from '../../components/ui'
import { TechnicalWord } from '../../components/TechnicalWord'
import type { ConversationItem } from '../../model/conversation'
import { entryLabel, nodeKindLabel } from '../../model/entry-label'
import { renderMarkdown } from '../../markdown/render'

/** How many items of the conversation the phone draws at once. */
const SHOWN = 80

/** No image has been imported: a renderer never fetches one on a person's behalf. */
const NO_IMAGES: ReadonlyMap<string, string> = new Map()

/** One item as the phone holds it. */
interface ReadNode {
  readonly id: string
  /** What the item is called, in words. */
  readonly role: string
  /** The kind's identifier, which is data on the row and never a word on the screen. */
  readonly kind: string
  readonly text: string
  /** True when the text is Markdown the allowlisted renderer draws. */
  readonly markdown?: boolean
  /** True when the text is made of technical words, paths here, that break at their separators. */
  readonly technical?: boolean
}

/** What the conversation holds, and what stands about it that a row cannot say. */
export function Stream({
  items,
  notes,
  panel,
  approval,
  refusal,
  emptyWords,
  openLink
}: {
  readonly items: readonly ConversationItem[]
  /** What the conversation does not show, said above what it does. */
  readonly notes: readonly string[]
  /** The pictures the host lists for the session, or nothing. */
  readonly panel: ReactNode
  /** The approval's notice, or nothing. */
  readonly approval: ReactNode
  /** Why the conversation could not be read, or null. */
  readonly refusal: string | null
  /** What an empty conversation says, or null where something else already says why it is empty. */
  readonly emptyWords: string | null
  readonly openLink: (url: string) => void
}): ReactNode {
  const nodes = useMemo(() => items.slice(-SHOWN).map(readNode), [items])
  return (
    <div className="m-stream" data-testid="mobile-conversation">
      {panel}
      {approval}
      {notes.length > 0 ? (
        <ul className="m-notes" data-testid="history-notes">
          {notes.map((note) => (
            <li key={note}>{note}</li>
          ))}
        </ul>
      ) : null}
      {refusal === null ? null : (
        <Banner tone="warning" title="This conversation could not be read" detail={refusal} />
      )}
      {nodes.length === 0
        ? emptyWords === null
          ? null
          : <p className="m-empty">{emptyWords}</p>
        : nodes.map((node) => (
            <div key={node.id} className="m-node" data-kind={node.kind}>
              <p className="m-node-role">{node.role}</p>
              {node.markdown ? (
                // The same allowlisted renderer the desktop window uses: an element tree from
                // a parser's tokens, never a string of markup.
                <div>
                  {renderMarkdown(node.text, {
                    openLink,
                    importImage: () => undefined,
                    importedImages: NO_IMAGES
                  })}
                </div>
              ) : (
                <p>{node.technical === true ? <TechnicalWord text={node.text} /> : node.text}</p>
              )}
            </div>
          ))}
    </div>
  )
}

/**
 * One item of the conversation, as the phone shows it.
 *
 * A phone shows less than a desktop window does, and what it shows is the item's own words rather
 * than a rendering of every kind it could be. Each kind names itself, so an item this build does not
 * draw fully is still one the person can see is there.
 */
function readNode(item: ConversationItem, index: number): ReadNode {
  if (item.source === 'entry') {
    const { entry } = item
    return {
      id: item.id,
      role: entryLabel(entry.kind),
      kind: entry.kind,
      text: entry.text,
      markdown: entry.kind === 'message'
    }
  }
  const outer = item.node as { id?: string; body?: Record<string, unknown> }
  const body = outer.body ?? {}
  // Only a string is text. A field that is not one is a node shape this build does not draw, and
  // showing "[object Object]" to a person would be worse than showing the kind alone.
  const text = (name: string): string => (typeof body[name] === 'string' ? body[name] : '')
  const kind = text('kind') || 'node'
  const id = outer.id ?? String(index)
  const read = (role: string, shown: string, markdown?: true): ReadNode => ({
    id,
    role,
    kind,
    text: shown,
    markdown
  })
  switch (kind) {
    case 'message':
      return read(text('author') || nodeKindLabel(kind), text('text'))
    case 'markdown':
      return read(nodeKindLabel(kind), text('source'), true)
    case 'tool': {
      const summary = text('summary')
      return read(
        `${nodeKindLabel(kind)} · ${text('name')}`,
        summary ? `${text('outcome')} · ${summary}` : text('outcome')
      )
    }
    case 'diff': {
      const files = (body['files'] as { path?: string; added?: number; removed?: number }[]) ?? []
      return {
        ...read(
          nodeKindLabel(kind),
          files.map((file) => `${file.path ?? ''} +${file.added ?? 0} −${file.removed ?? 0}`).join(', ')
        ),
        technical: true
      }
    }
    case 'approval_ref':
      return read(nodeKindLabel(kind), 'A decision is waiting in the inbox.')
    case 'action_group':
      return read(nodeKindLabel(kind), text('label'))
    default:
      // A kind this build does not draw fully is still named, in words: its identifier is data.
      return read(nodeKindLabel(kind), '')
  }
}
