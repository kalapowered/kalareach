import { beforeAll, describe, expect, it } from 'vitest';

describe('set-up', () => {
  beforeAll(() => {
    throw new Error('the set-up failed');
  });
  it('is stopped first', () => {
    expect(1).toBe(1);
  });
  it('is stopped second', () => {
    expect(1).toBe(1);
  });
});
