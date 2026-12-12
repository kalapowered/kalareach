/**
 * Says on a box that scrolls which of its edges cuts something off: `data-cut` holds `before` where part of what it
 * holds lies above its window and `after` where part lies below it, and holds nothing where all of it shows. The style
 * file draws a short fade at a cut edge, so that a line that stops at the edge is seen to go on. Nothing here moves
 * the box: a person's scroll stays where the person left it. Returns what ends the watch.
 */

export function watchCutEdges(box: HTMLElement): () => void {
  const mark = () => {
    const before = box.scrollTop > 1
    const after = box.scrollTop + box.clientHeight < box.scrollHeight - 1
    const words = before && after ? 'before after' : before ? 'before' : after ? 'after' : ''
    if (words === '') box.removeAttribute('data-cut')
    else if (box.getAttribute('data-cut') !== words) box.setAttribute('data-cut', words)
  }
  mark()
  box.addEventListener('scroll', mark, { passive: true })
  if (typeof ResizeObserver === 'undefined' || typeof MutationObserver === 'undefined') {
    return () => {
      box.removeEventListener('scroll', mark)
    }
  }
  // The box and each part in it: a part growing changes what is cut without changing the box's own size.
  const sizes = new ResizeObserver(mark)
  const watchParts = () => {
    sizes.disconnect()
    sizes.observe(box)
    for (const part of Array.from(box.children)) sizes.observe(part)
  }
  watchParts()
  const changes = new MutationObserver(() => {
    watchParts()
    mark()
  })
  changes.observe(box, { childList: true, subtree: true, characterData: true })
  return () => {
    box.removeEventListener('scroll', mark)
    sizes.disconnect()
    changes.disconnect()
  }
}
