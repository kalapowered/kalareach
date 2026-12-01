import test, { describe, it } from 'node:test'
import assert from 'node:assert'

test('passes', () => {})

test('fails', () => {
  assert.equal(1, 2)
})

test('skipped with text', { skip: 'not now' }, () => {})

test('skipped plainly', { skip: true }, () => {})

test('todo that passes', { todo: 'later' }, () => {})

test('todo that fails', { todo: true }, () => {
  throw new Error('still to do')
})

test('skip that would fail', { skip: 'why' }, () => {
  throw new Error('not run')
})

describe('outer', () => {
  describe('deep', () => {
    it('inner one', () => {})
    it('inner two', () => {
      assert.equal(1, 2)
    })
  })
  it('sibling', () => {})
})

for (const name of ['alpha', 'alpha', 'beta']) {
  test(`row ${name}`, () => {})
}

for (const attempt of [1, 2]) {
  it('same title', () => {
    if (attempt === 2) throw new Error('second row')
  })
}

test('with subtests', async (t) => {
  await t.test('first subtest', () => {})
  await t.test('second subtest', () => {})
})

test('call split across lines',
  () => {})

test
  .skip('chained skip', () => {})
