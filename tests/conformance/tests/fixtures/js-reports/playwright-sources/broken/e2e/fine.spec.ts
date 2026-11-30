import { test, expect } from '@playwright/test'

test('passes beside a file that does not load', async () => {
  expect(1).toBe(1)
})
