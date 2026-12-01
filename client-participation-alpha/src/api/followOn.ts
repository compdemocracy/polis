/**
 * The Rust vote writer answers a stored vote with a `followOn` object that
 * says what became of the work after the vote: the star, the next comment and
 * the notification state. `followOn.nextComment` is "complete" when the reply
 * carries a next comment, "absent" when none is left, and "degraded" when the
 * vote was stored but the next comment could not be picked in time.
 *
 * Only "degraded" means "ask again". The Node server never sends `followOn`,
 * so a reply from Node is never degraded and its behaviour is unchanged.
 */
export type FollowOnState = 'absent' | 'complete' | 'degraded'

export interface FollowOn {
  star?: FollowOnState
  nextComment?: FollowOnState
  notifications?: string
}

/** True when a vote reply has no next comment because it was degraded, not because none is left. */
export function nextCommentDegraded(reply: unknown): boolean {
  if (!reply || typeof reply !== 'object') return false
  const { nextComment, followOn } = reply as { nextComment?: unknown; followOn?: unknown }
  if (nextComment) return false
  if (!followOn || typeof followOn !== 'object') return false
  return (followOn as FollowOn).nextComment === 'degraded'
}
