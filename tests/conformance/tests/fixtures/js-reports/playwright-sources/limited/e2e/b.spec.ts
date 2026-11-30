import { test, expect } from '@playwright/test'

test('is in the file after the failure', async () => {
  expect(1).toBe(1)
})
