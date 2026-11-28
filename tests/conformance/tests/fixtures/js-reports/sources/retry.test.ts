import { describe, expect, it } from 'vitest';

let attempts = 0;

describe('relay', () => {
  it('passes on its second attempt', { retry: 2 }, () => {
    attempts += 1;
    expect(attempts).toBe(2);
  });
});
