/**
 * The scripted host's quiet items that ask this phone to open a web address.
 *
 * Native code keeps each item's address and answers the page with facts it draws; the page never
 * holds the address. A test scripts what the view of one item answers. Opening is the stand-in for
 * the platform: it opens nothing, and records the lines the page drew. Like native code, it opens an
 * item only where the line equals the one the facts gave.
 */

import type {
  LinkItemDismissed,
  LinkItemOpened,
  LinkItemOpenParams,
  LinkItemParams,
  LinkItemView,
  LinkRefusal,
  LinkRefusalKind
} from './port'

/** What a scripted host's quiet items can be told to do. */
export interface FakeLinkItems {
  /**
   * Scripts what the view of one question answers. A question with nothing scripted is not an
   * item, and every command refuses it as such.
   */
  script(questionId: string, view: LinkItemView): void
  /**
   * Makes the next open answer `answer`, whatever the item, and then answers as before. A refusal,
   * `no_browser` and `hand_off_failed` among them, opens and ends nothing: the item stays for
   * another press. An open answered `opened` with `ended` false consumes the item: a later view
   * answers `consumed`, and a later open is refused as busy.
   */
  answerNextOpen(answer: LinkItemOpened): void
  /** The lines the page asked to open, in order, for the items the stand-in opened. */
  readonly opened: readonly LinkItemOpenParams[]
  /** The items the page asked to end, in order. */
  readonly dismissed: readonly LinkItemParams[]
}

function refused(kind: LinkRefusalKind): {
  readonly outcome: 'refused'
  readonly refusal: LinkRefusal
} {
  return { outcome: 'refused', refusal: { kind } }
}

/** The quiet items of the scripted host. */
export class ScriptedLinkItems implements FakeLinkItems {
  readonly #views = new Map<string, LinkItemView>()
  /** The items whose address was handed over and whose end on the computer was not confirmed. */
  readonly #consumed = new Set<string>()
  #next: LinkItemOpened | null = null
  readonly opened: LinkItemOpenParams[] = []
  readonly dismissed: LinkItemParams[] = []

  script(questionId: string, view: LinkItemView): void {
    this.#views.set(questionId, view)
  }

  answerNextOpen(answer: LinkItemOpened): void {
    this.#next = answer
  }

  view(params: LinkItemParams): LinkItemView {
    if (this.#consumed.has(params.question_id)) return { outcome: 'consumed' }
    return this.#views.get(params.question_id) ?? refused('not_an_item')
  }

  open(params: LinkItemOpenParams): LinkItemOpened {
    const view = this.view(params)
    if (view.outcome === 'refused') return view
    if (view.outcome === 'consumed') return refused('busy')
    if (view.facts.revision !== params.expected_revision) return refused('changed')
    if (view.facts.drawn !== params.drawn) return refused('mismatch')
    const answer = this.#next ?? { outcome: 'opened', ended: true }
    this.#next = null
    if (answer.outcome === 'opened') {
      this.opened.push(params)
      if (!answer.ended) this.#consumed.add(params.question_id)
    }
    return answer
  }

  dismiss(params: LinkItemParams): LinkItemDismissed {
    const view = this.view(params)
    if (view.outcome === 'refused' && view.refusal.kind === 'not_an_item') return view
    this.dismissed.push(params)
    return { outcome: 'ended' }
  }
}
