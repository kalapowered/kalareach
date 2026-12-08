/**
 * The test object of every spec that draws the phone: the runner's own, with one guard added to it.
 *
 * A page error (an exception that nothing catches, such as React's limit on nested updates, which takes the whole
 * screen away) fails the case that met it, whatever that case asserts. Without the guard such a case can still pass,
 * because an assertion about one control does not notice that the rest of the screen is gone.
 *
 * A spec takes the guard by importing from here what it imported from '@playwright/test': this module gives back all
 * of that package's exports, with its own `test` in place of the runner's.
 *
 * ONE notice is allowed, by its whole text: the browser's own 'ResizeObserver loop completed with undelivered
 * notifications.' It is no exception of the page: an observer's callback changed a layout that it observes, and the
 * browser delivers the rest one frame later. A loop through the observers is not caught here but by the cases' steady
 * reads, which compare the page's state over a moment. The count of the notices that a case met is printed under
 * OBSERVER-NOTICE.
 */

import { expect, test as base } from '@playwright/test'

export * from '@playwright/test'

const OBSERVER_NOTICE = 'ResizeObserver loop completed with undelivered notifications.'

/** How much of an error's first line the failure shows. */
const LINE_LIMIT = 300

export const test = base.extend<{ pageErrors: void }>({
  pageErrors: [
    async ({ context }, use, info) => {
      const seen: string[] = []
      let notices = 0
      // The context's own event, which every page of the case's context reports to, a page that the case opens included.
      context.on('weberror', (webError) => {
        const { message } = webError.error()
        if (message === OBSERVER_NOTICE) {
          notices += 1
          return
        }
        seen.push(message.split('\n', 1)[0].slice(0, LINE_LIMIT))
      })
      await use()
      if (notices > 0) console.log(`OBSERVER-NOTICE ${info.project.name}, ${info.title}: ${String(notices)}`)
      expect(seen, 'uncaught page errors during the case').toEqual([])
    },
    { auto: true }
  ]
})
