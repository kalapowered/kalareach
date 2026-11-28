import { describe, expect, it } from 'vitest';

describe('rows', () => {
  it.each([1, 2])('shares a title', (n) => {
    expect(n).toBeGreaterThan(0);
  });
  it.each([1, 2])('shares a title and fails in its second row', (n) => {
    expect(n).toBe(1);
  });
});
