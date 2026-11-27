/**
 * What two surfaces do to one part that both hold, in each engine's own `inert` attribute.
 *
 * No path of the product opens two surfaces over the same part, and the hook supports it, so these
 * cases use the harness's page for it (`?holds`): one part that the page makes inert by its own rule,
 * and two surfaces that hold it. Setting `inert` to true on a part that already has it writes the
 * attribute again, and in both engines that tells every observer of the part: two holds that each
 * answered a write by writing would answer each other without end. A script that runs before the page
 * counts the writes to `inert` and stops answering after a few hundred, so that a hold that writes
 * without end fails its case and does not stop the browser.
 */

import { expect, test, type Page } from '@playwright/test'

/** How many writes to `inert` a case allows its holds before it calls them a loop. */
const A_FEW = 20

const ORDERS = [
  ['the one that opened first', 'first'],
  ['the one that opened second', 'second']
] as const

type Switch = 'narrow' | 'first' | 'second'

interface Counting {
  writes: number
}

async function openFixture(page: Page): Promise<void> {
  await page.addInitScript(() => {
    const native = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'inert')
    if (native?.set === undefined) return
    const counting: Counting = { writes: 0 }
    Object.defineProperty(window, 'krInertWrites', { value: counting })
    Object.defineProperty(HTMLElement.prototype, 'inert', {
      configurable: true,
      enumerable: native.enumerable ?? false,
      get(this: HTMLElement): unknown {
        return native.get?.call(this)
      },
      set(this: HTMLElement, value: boolean) {
        counting.writes += 1
        if (counting.writes > 300) return
        native.set?.call(this, value)
      }
    })
  })
  await page.goto('/harness.html?holds')
  await page.locator('[data-kr-holds-fixture]').waitFor()
}

/** Presses one of the page's controls, and lets what that sets going end. */
async function flip(page: Page, which: Switch): Promise<void> {
  await page.locator(`[data-switch="${which}"]`).click()
  await page.evaluate(
    () =>
      new Promise<void>((done) => {
        requestAnimationFrame(() => {
          requestAnimationFrame(() => {
            done()
          })
        })
      })
  )
}

const writesOf = (page: Page): Promise<number> =>
  page.evaluate(() => (window as unknown as { krInertWrites: Counting }).krInertWrites.writes)

test.describe('a part that two surfaces hold at once', () => {
  test('is the engine’s own: setting inert on a part that has it tells its observers again', async ({ page }) => {
    await openFixture(page)
    const told = await page.evaluate(
      () =>
        new Promise<number>((done) => {
          const part = document.querySelector('[data-part]') as HTMLElement
          part.setAttribute('inert', '')
          let seen = 0
          const watch = new MutationObserver((records) => {
            seen += records.length
          })
          setTimeout(() => {
            watch.observe(part, { attributes: true, attributeFilter: ['inert'] })
            part.setAttribute('inert', '')
            setTimeout(() => {
              watch.disconnect()
              part.removeAttribute('inert')
              done(seen)
            }, 50)
          }, 0)
        })
    )
    expect(told, 'a write of the value the part already has is told to the observers').toBe(1)
  })

  for (const [name, closesFirst] of ORDERS) {
    test(`holds it until the last of the two lets go, and then gives it back as the page made it, when ${name} closes first`, async ({
      page
    }) => {
      await openFixture(page)
      const part = page.locator('[data-part]')
      await flip(page, 'first')
      await flip(page, 'second')
      expect(await writesOf(page), 'the two holds do not write the part again and again').toBeLessThan(A_FEW)
      await expect(part, 'both hold it').toHaveJSProperty('inert', true)

      await flip(page, 'narrow')
      await expect(part, 'the page made it inert, and it stays so').toHaveJSProperty('inert', true)
      await flip(page, 'narrow')
      await expect(part, 'the page made it reachable, and both still hold it').toHaveJSProperty('inert', true)

      await flip(page, closesFirst)
      await expect(part, 'the other surface still holds it').toHaveJSProperty('inert', true)
      await flip(page, 'narrow')
      await expect(part, 'the page made it inert while the other surface holds it').toHaveJSProperty('inert', true)
      await flip(page, 'narrow')
      await expect(part, 'the page made it reachable while the other surface holds it').toHaveJSProperty('inert', true)
      await flip(page, closesFirst === 'first' ? 'second' : 'first')
      await expect(part, 'it is as the page last made it').toHaveJSProperty('inert', false)

      // The page's last value is the one it goes back to: made inert while held, it stays inert.
      await flip(page, 'first')
      await flip(page, 'second')
      await flip(page, 'narrow')
      await flip(page, closesFirst)
      await expect(part).toHaveJSProperty('inert', true)
      await flip(page, closesFirst === 'first' ? 'second' : 'first')
      await expect(part, 'it is as the page last made it').toHaveJSProperty('inert', true)
      expect(await writesOf(page), 'the holds wrote the part a few times, not without end').toBeLessThan(2 * A_FEW)
    })

    test(`goes back to the closed sidebar it found, when ${name} closes first`, async ({ page }) => {
      await openFixture(page)
      const part = page.locator('[data-part]')
      await flip(page, 'narrow')
      await flip(page, 'first')
      await flip(page, 'second')
      await expect(part).toHaveJSProperty('inert', true)
      await flip(page, closesFirst)
      await expect(part, 'the other surface still holds it').toHaveJSProperty('inert', true)
      await flip(page, closesFirst === 'first' ? 'second' : 'first')
      await expect(part, 'it is as it was found').toHaveJSProperty('inert', true)
      expect(await writesOf(page), 'the holds do not write the part again and again').toBeLessThan(A_FEW)
    })
  }
})
