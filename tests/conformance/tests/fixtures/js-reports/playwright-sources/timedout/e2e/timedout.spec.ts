import { test } from '@playwright/test'

const wait = () => new Promise((resolve) => setTimeout(resolve, 5000))

test('runs past its time in every attempt', async () => {
  await wait()
})

test('runs past its time once and then passes', async ({}, testInfo) => {
  if (testInfo.retry === 0) await wait()
})
