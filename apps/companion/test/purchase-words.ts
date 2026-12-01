/**
 * Words a purchase surface is made of, and the stems of the words that take endings ("purchas"
 * holds "purchasing" and "purchasable").
 *
 * The tests read the rendered account panel and fail on any of them. It is a coarse instrument and
 * that is the point: the panel has no reason to contain them, so a build that grows one fails
 * there rather than at review.
 */
export const PURCHASE_WORDS: readonly string[] = [
  'buy',
  'purchase',
  'purchas',
  'subscribe',
  'subscription',
  'subscri',
  'upgrade',
  'upgrad',
  'checkout',
  'payment',
  'card',
  'billing',
  'price',
  'pricing',
  'pric',
  'plan',
  'free trial',
  'per month'
]
