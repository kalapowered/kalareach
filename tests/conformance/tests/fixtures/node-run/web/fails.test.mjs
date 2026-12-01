// KR-REQ-05.01: every test in this file.
import test from 'node:test'

test('breaks', () => {
  throw new Error('an ordinary failure')
})

test('works beside it', () => {})
