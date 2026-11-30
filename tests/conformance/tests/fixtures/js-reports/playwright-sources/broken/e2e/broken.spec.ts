import { test, expect } from '@playwright/test'

throw new Error('this file fails when it loads')

test('is never declared', async () => {
  expect(1).toBe(1)
})
