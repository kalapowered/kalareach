import { BACK_LAYER, useBackItem } from '../components/back-stack'

/**
 * Stands one page of a pairing in the Back stack while `active` is true. The page ends with a stop of
 * its own (the wait for an approval and the reconnection with Stop waiting, a pasted invitation with
 * Cancel), so the platform's Back is that control: `stop` asks for it.
 *
 * The item's screen name carries the stop. While a stop is out the page's controls are inert and the
 * next Back asks for nothing more; a Back after that finds no item and does what a Back does at a page
 * with none. When the host refuses the stop the name changes back, so the item stands again and the
 * next Back asks for the stop anew instead of leaving the application.
 *
 * Every page of a pairing that ends with a stop of its own, on the first run and in the Computers
 * place, goes through here.
 */
export function usePairingStopBack(active: boolean, stopOut: boolean, stop: () => void): void {
  useBackItem(BACK_LAYER.page, active, stop, stopOut ? 'stop out' : 'stop free')
}
