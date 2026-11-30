import { test, expect } from '@playwright/test'

test('passes', async () => {
  expect(1).toBe(1)
})

test('fails', async () => {
  expect(1).toBe(2)
})

test('fails in the second project only', async ({}, info) => {
  expect(info.project.name).toBe('one')
})

test.describe('declared', () => {
  test.skip('skipped by its title', async () => {})

  test('skipped at run time with a reason', async () => {
    test.skip(true, 'needs the second server')
  })

  test.fixme('fixme by its title', async () => {})

  test('fixme at run time with a reason', async () => {
    test.fixme(true, 'waits for the next release')
  })
})

test.describe('declared to fail', () => {
  test('fails as it says', async () => {
    test.fail()
    expect(1).toBe(2)
  })

  test('passes though it says it fails', async () => {
    test.fail()
    expect(1).toBe(1)
  })
})

test.describe('retries', () => {
  test('passes on the second attempt', async ({}, info) => {
    expect(info.retry).toBeGreaterThan(0)
  })

  test('passes on the third attempt', async ({}, info) => {
    expect(info.retry).toBeGreaterThan(1)
  })

  test('fails once and then declares itself skipped', async ({}, info) => {
    test.skip(info.retry > 0, 'not on a retry')
    expect(info.retry).toBeGreaterThan(5)
  })
})

test.describe.serial('serial', () => {
  test('fails first', async () => {
    expect(1).toBe(2)
  })

  test('is not run after the failure', async () => {
    expect(1).toBe(1)
  })
})
