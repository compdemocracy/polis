import { nextCommentDegraded } from '../followOn'

const followOn = (nextComment: string) => ({
  star: 'absent',
  nextComment,
  notifications: 'best_effort'
})

describe('nextCommentDegraded', () => {
  it('is true only for a reply with no next comment and followOn.nextComment "degraded"', () => {
    expect(nextCommentDegraded({ currentPid: 1, followOn: followOn('degraded') })).toBe(true)
  })

  it('is false for every reply the Node server sends (no followOn)', () => {
    expect(nextCommentDegraded({ currentPid: 1 })).toBe(false)
    expect(nextCommentDegraded({ currentPid: 1, nextComment: { tid: 2, txt: 'x' } })).toBe(false)
    expect(nextCommentDegraded({})).toBe(false)
  })

  it('is false when nothing is left or the next comment came with the reply', () => {
    expect(nextCommentDegraded({ followOn: followOn('absent') })).toBe(false)
    expect(
      nextCommentDegraded({ nextComment: { tid: 2, txt: 'x' }, followOn: followOn('complete') })
    ).toBe(false)
  })

  it('is false for anything that is not a reply object', () => {
    for (const value of [
      undefined,
      null,
      'degraded',
      0,
      { followOn: null },
      { followOn: 'degraded' }
    ]) {
      expect(nextCommentDegraded(value)).toBe(false)
    }
  })
})
