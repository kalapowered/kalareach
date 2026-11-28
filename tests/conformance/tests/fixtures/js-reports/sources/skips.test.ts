import { describe, expect, it } from 'vitest';

describe('surface', () => {
  it('draws', () => {
    expect(1).toBe(1);
  });
  it.skip('is declared skipped', () => {});
  it.todo('is declared todo');
});
