// KR-REQ-06.01: every test in this file.
import { test as spec, describe as group } from 'node:test'
import test from 'node:test'

spec('a test by an alias', () => {})

group('a suite by an alias', () => {
  spec('a test in it by an alias', () => {})
})

test('a test with a subtest', async (t) => {
  await t.test('a subtest', () => {})
})
