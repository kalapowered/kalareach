import { describe, expect, it } from 'vitest';

describe('mixed', () => {
  it('fails ordinarily', () => {
    expect(1).toBe(2);
  });
  it.skip('is declared skipped beside a failure', () => {});
  it('passes beside a failure', () => {
    expect(1).toBe(1);
  });
});
