import { polis2SignupPath } from './polis2Signup';

describe('polis2SignupPath', () => {
  it.each([undefined, null, ''])('treats %p as no sign-up screen', (value) => {
    expect(polis2SignupPath(value)).toBeNull();
  });

  it('returns the path the build derived', () => {
    expect(polis2SignupPath('/account/polis2')).toBe('/account/polis2');
  });

  it('ignores the removed POLIS2_SIGNUP_PATH setting', () => {
    const saved = process.env.POLIS2_SIGNUP_PATH;
    process.env.POLIS2_SIGNUP_PATH = '/account/polis2';
    try {
      expect(polis2SignupPath()).toBeNull();
    } finally {
      if (saved === undefined) delete process.env.POLIS2_SIGNUP_PATH;
      else process.env.POLIS2_SIGNUP_PATH = saved;
    }
  });
});
