// KR-REQ-05.01: every test in this file.
import { describe, it, before } from 'node:test'

describe('a suite whose set-up fails', () => {
  before(() => {
    throw new Error('the set-up failed\nthis second line says more')
  })

  it('has a child', () => {})
})
