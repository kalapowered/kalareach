// KR-REQ-05.01: every test in this file.
import test from 'node:test'

throw new Error('this file cannot load')

test('never registers', () => {})
