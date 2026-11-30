import { test, expect } from '@playwright/test'

test('fails after a moment', async () => {
  await new Promise((resolve) => setTimeout(resolve, 2000))
  expect(1).toBe(2)
})

test('is still running when the run stops', async () => {
  await new Promise((resolve) => setTimeout(resolve, 60000))
})

test('has not started when the run stops', async () => {
  expect(1).toBe(1)
})
