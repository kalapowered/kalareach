import { test, expect } from '@playwright/test'

test('fails first', async () => {
  expect(1).toBe(2)
})

test('would pass after the failure', async () => {
  expect(1).toBe(1)
})
