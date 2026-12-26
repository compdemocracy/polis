import polis2SignupStrings from '../strings/polis2Signup'
import { polis2Signup, polis2SignupAddress } from './polis2Signup'

const written = { body: 'Made-up body for the test.', link: 'Made-up link words' }

describe('polis2SignupAddress', () => {
  it.each([undefined, null, '', '   ', 42])('treats %p as unset', (value) => {
    expect(polis2SignupAddress(value)).toBeNull()
  })

  it.each([
    'javascript:alert(1)',
    'ftp://example.invalid/form',
    'mailto:someone@example.invalid',
    'data:text/html,hello',
    'example.invalid/form',
    '/relative/form',
    'https://'
  ])('treats the non-http(s) value %p as unset', (value) => {
    expect(polis2SignupAddress(value)).toBeNull()
  })

  it.each(['https://example.invalid/form', 'http://example.invalid/form?x=1'])(
    'accepts %p',
    (value) => {
      expect(polis2SignupAddress(value)).toBe(value)
    }
  )

  it('trims the address', () => {
    expect(polis2SignupAddress('  https://example.invalid/form  ')).toBe(
      'https://example.invalid/form'
    )
  })
})

describe('polis2Signup', () => {
  it('ships with empty strings, so nothing is shown yet', () => {
    expect(polis2SignupStrings).toEqual({ body: '', link: '' })
    expect(polis2Signup('https://example.invalid/form')).toBeNull()
  })

  it('needs the address', () => {
    expect(polis2Signup(undefined, written)).toBeNull()
    expect(polis2Signup('javascript:alert(1)', written)).toBeNull()
  })

  it.each([
    [{ body: '', link: '' }],
    [{ body: 'Made-up body', link: '' }],
    [{ body: '', link: 'Made-up link' }],
    [{ body: '  ', link: '  ' }],
    [{}]
  ])('needs both strings: %p', (strings) => {
    expect(polis2Signup('https://example.invalid/form', strings)).toBeNull()
  })

  it('returns the address and both strings when all are set', () => {
    expect(polis2Signup('https://example.invalid/form', written)).toEqual({
      address: 'https://example.invalid/form',
      ...written
    })
  })
})
