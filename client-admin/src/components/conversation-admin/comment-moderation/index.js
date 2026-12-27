// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

import { Routes, Route, Link, useParams, useLocation } from 'react-router'
import { useAuth } from 'react-oidc-context'
import { useEffect, useRef } from 'react'
import { useSelector, useDispatch } from 'react-redux'

import { populateAllCommentStores } from '../../../actions'
import { selectModerationQueue } from '../../../reducers/createModerationReducer'
import ModerateCommentsAccepted from './ModerateCommentsAccepted'
import ModerateCommentsRejected from './ModerateCommentsRejected'
import ModerateCommentsTodo from './ModerateCommentsTodo'

const pollFrequency = 60000

// The server's total when the list is paginated, otherwise the number of comments loaded.
// Nothing is shown until one of them is known.
const renderCount = (pagination, comments) => {
  if (pagination?.total !== undefined) {
    return <span className="mod-count">{pagination.total}</span>
  }
  return Array.isArray(comments) ? <span className="mod-count">{comments.length}</span> : null
}

const CommentModeration = () => {
  const dispatch = useDispatch()
  const params = useParams()
  const location = useLocation()
  const { isLoading, isAuthenticated } = useAuth()
  const unmoderated = useSelector((state) =>
    selectModerationQueue(state, 'mod_comments_unmoderated')
  )
  const accepted = useSelector((state) => selectModerationQueue(state, 'mod_comments_accepted'))
  const rejected = useSelector((state) => selectModerationQueue(state, 'mod_comments_rejected'))
  const page = useRef({ limit: 50, offset: 0 })

  const handlePageChange = (offset, limit) => {
    page.current = { offset, limit }
    dispatch(populateAllCommentStores(params.conversation_id, limit, offset))
  }

  useEffect(() => {
    if (!params.conversation_id || isLoading || !isAuthenticated) return
    page.current = { limit: 50, offset: 0 }
    const refresh = () => {
      const { limit, offset } = page.current
      dispatch(populateAllCommentStores(params.conversation_id, limit, offset))
    }
    refresh()
    const timer = setInterval(refresh, pollFrequency)
    return () => clearInterval(timer)
  }, [dispatch, params.conversation_id, isLoading, isAuthenticated])

  // A shorter queue can have no entries at the previous queue's offset.
  useEffect(() => {
    if (page.current.offset > 0) handlePageChange(0, page.current.limit)
  }, [location.pathname])

  const url = location.pathname.split('/')[4]

  return (
    <div className="admin-mod">
      <header className="admin-title">
        <h1>Moderate</h1>
      </header>
      <nav className="mod-tabs" aria-label="Comment status">
        <Link
          className="mod-tab"
          data-testid="mod-queue"
          aria-current={url ? undefined : 'page'}
          to="../comments">
          Unmoderated {renderCount(unmoderated.pagination, unmoderated.unmoderated_comments)}
        </Link>
        <Link
          className="mod-tab"
          data-testid="filter-approved"
          aria-current={url === 'accepted' ? 'page' : undefined}
          to="../comments/accepted">
          Accepted {renderCount(accepted.pagination, accepted.accepted_comments)}
        </Link>
        <Link
          className="mod-tab"
          data-testid="filter-rejected"
          aria-current={url === 'rejected' ? 'page' : undefined}
          to="../comments/rejected">
          Rejected {renderCount(rejected.pagination, rejected.rejected_comments)}
        </Link>
      </nav>
      <Routes>
        <Route
          path="/"
          element={
            <ModerateCommentsTodo
              pagination={unmoderated.pagination}
              onPageChange={handlePageChange}
              loading={unmoderated.loading}
            />
          }
        />
        <Route
          path="accepted"
          element={
            <ModerateCommentsAccepted
              pagination={accepted.pagination}
              onPageChange={handlePageChange}
              loading={accepted.loading}
            />
          }
        />
        <Route
          path="rejected"
          element={
            <ModerateCommentsRejected
              pagination={rejected.pagination}
              onPageChange={handlePageChange}
              loading={rejected.loading}
            />
          }
        />
      </Routes>
    </div>
  )
}

export default CommentModeration
