import { describe, it, before, after, test } from 'node:test'

describe('broken setup', () => {
  before(() => {
    throw new Error('setup failed')
  })
  it('first child', () => {})
  describe('nested', () => {
    it('grandchild', () => {})
  })
})

describe('broken teardown', () => {
  it('ran before the teardown', () => {})
  after(() => {
    throw new Error('teardown failed')
  })
})

describe('healthy suite with a failing child', () => {
  it('good child', () => {})
  it('bad child', () => {
    throw new Error('child failed')
  })
})

test('parent that times out', { timeout: 20 }, async (t) => {
  await t.test('child still running', async () => {
    await new Promise((resolve) => setTimeout(resolve, 300))
  })
})
