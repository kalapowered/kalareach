import { afterAll, describe, expect, it } from 'vitest';

describe('tear-down', () => {
  afterAll(() => {
    throw new Error('the tear-down failed');
  });
  it('passes before the tear-down', () => {
    expect(1).toBe(1);
  });
});
