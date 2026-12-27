// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

import { useEffect } from 'react'
import PropTypes from 'prop-types'
import strings from '../../strings/strings'
import { useSelector, useDispatch } from 'react-redux'
import { populateAllCommentStores } from '../../actions'
import { selectModerationQueue } from '../../reducers/createModerationReducer'
import { useAuth } from 'react-oidc-context'

const ConversationHasCommentsCheck = ({ conversation_id, strict_moderation, loading }) => {
  const dispatch = useDispatch()
  const { isLoading, isAuthenticated } = useAuth()

  const { accepted_comments } = useSelector((state) =>
    selectModerationQueue(state, 'mod_comments_accepted')
  )
  const { rejected_comments } = useSelector((state) =>
    selectModerationQueue(state, 'mod_comments_rejected')
  )
  const { unmoderated_comments } = useSelector((state) =>
    selectModerationQueue(state, 'mod_comments_unmoderated')
  )

  useEffect(() => {
    if (conversation_id && isAuthenticated && !isLoading) {
      dispatch(populateAllCommentStores(conversation_id))
    }
  }, [dispatch, conversation_id, isLoading, isAuthenticated])

  const createCommentMarkup = () => {
    const numAccepted = Array.isArray(accepted_comments) ? accepted_comments.length : 0
    const numUnmoderated = Array.isArray(unmoderated_comments) ? unmoderated_comments.length : 0

    const isStrictMod = strict_moderation
    const numVisible = numAccepted + (isStrictMod ? 0 : numUnmoderated)

    let s = ''
    if (numVisible === 0) {
      if (isStrictMod && numUnmoderated > 0) {
        s = strings('share_but_no_visible_comments_warning')
      } else {
        s = strings('share_but_no_comments_warning')
      }
      return <div className="share-notice">{s}</div>
    } else {
      return null
    }
  }

  const shouldShowLoading =
    loading ||
    isLoading ||
    !conversation_id ||
    accepted_comments === null ||
    rejected_comments === null ||
    unmoderated_comments === null

  return (
    <div role="status">
      {!shouldShowLoading ? (
        createCommentMarkup()
      ) : (
        <p className="share-loading admin-muted">Loading accepted comments...</p>
      )}
    </div>
  )
}

ConversationHasCommentsCheck.propTypes = {
  conversation_id: PropTypes.string,
  strict_moderation: PropTypes.bool,
  loading: PropTypes.bool
}

export default ConversationHasCommentsCheck
