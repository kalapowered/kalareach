import { it } from 'vitest';

throw new Error('the file cannot be collected');

it('is never collected', () => {});
