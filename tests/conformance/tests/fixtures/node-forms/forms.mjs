// KR-REQ-06.01: every test in this file.
import test, { describe, it, suite } from 'node:test'

test('a test by the default import', () => {})

describe('a suite', () => {
  it('a test by the named import', () => {})
  test('a test by the default import in a suite', () => {})
})

suite('a suite by its other name', () => {
  it('a test in it', () => {})
})
