import { polis2SignupPath } from './polis2Signup';

describe('polis2SignupPath', () => {
  it.each([undefined, null, '', '   ', 42])('treats %p as unset', (value) => {
    expect(polis2SignupPath(value)).toBeNull();
  });

  it.each([
    'https://example.invalid/form',
    '//example.invalid/form',
    '/\\example.invalid/form',
    'account/polis2',
    'javascript:alert(1)',
  ])('treats %p, which is not a path on this site, as unset', (value) => {
    expect(polis2SignupPath(value)).toBeNull();
  });

  it('accepts and trims a path on this site', () => {
    expect(polis2SignupPath(' /account/polis2 ')).toBe('/account/polis2');
  });

  it('reads the build input by default, unset in a plain test run', () => {
    const saved = process.env.POLIS2_SIGNUP_PATH;
    delete process.env.POLIS2_SIGNUP_PATH;
    try {
      expect(polis2SignupPath()).toBeNull();
      process.env.POLIS2_SIGNUP_PATH = '/account/polis2';
      expect(polis2SignupPath()).toBe('/account/polis2');
    } finally {
      if (saved === undefined) delete process.env.POLIS2_SIGNUP_PATH;
      else process.env.POLIS2_SIGNUP_PATH = saved;
    }
  });
});
