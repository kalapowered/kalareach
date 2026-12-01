// KR-REQ-05.01: every test in this file.
import test, { describe } from 'node:test'

test('passes', () => {})

test('is skipped', { skip: 'later' }, () => {})

test('is a to-do that fails', { todo: true }, () => {
  throw new Error('still to do')
})

describe('a suite', () => {
  test('has a test', () => {})
})
