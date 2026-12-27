// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

import { useAuth } from 'react-oidc-context'
import { useLocation, useNavigate } from 'react-router'
import { useSelector, useDispatch } from 'react-redux'
import { useState, useEffect, useCallback } from 'react'

import { handleCreateConversationSubmit, populateConversationsStore } from '../../actions'
import { isSuperAdmin } from '../../util/auth'
import Conversation from './Conversation'
import Pagination from '../conversation-admin/Pagination'
import PolisNet, { isAuthReady } from '../../util/net'
import Url from '../../util/url'

const Conversations = () => {
  const dispatch = useDispatch()
  const location = useLocation()
  const navigate = useNavigate()
  const { isAuthenticated, isLoading } = useAuth()
  const { conversations, loading, error } = useSelector((state) => state.conversations)

  const userState = useSelector((state) => state.user)
  const superAdmin = isSuperAdmin(userState)

  const [interstitialVisible, setInterstitialVisible] = useState(false)
  const [activeView, setActiveView] = useState('my') // 'my' | 'all'
  const [allConversations, setAllConversations] = useState(null)
  const [allLoading, setAllLoading] = useState(false)
  const [allError, setAllError] = useState(null)
  const [allPagination, setAllPagination] = useState(null)

  const [filters, setFilters] = useState({
    owner_email: '',
    is_active: '', // '', true, false
    recently_updated_days: '',
    recently_created_days: '',
    min_comment_count: '',
    min_participant_count: ''
  })
  const [sort, setSort] = useState({ sort_by: 'updated', sort_dir: 'desc' })

  const [filterState] = useState({
    filterMinParticipantCount: 0,
    sort: 'participant_count'
  })

  const loadConversationsIfNeeded = useCallback(() => {
    const authSystemReady = isAuthReady()

    if (!isLoading && isAuthenticated && authSystemReady) {
      if (activeView === 'my') {
        if (!loading && !conversations) {
          dispatch(populateConversationsStore())
        }
      } else if (activeView === 'all' && superAdmin) {
        if (!allLoading && !allConversations) {
          setAllLoading(true)
          setAllError(null)
          const qs = new URLSearchParams()
          if (filters.owner_email) qs.set('owner_email', filters.owner_email)
          if (filters.is_active !== '') qs.set('is_active', String(filters.is_active))
          if (filters.recently_updated_days)
            qs.set('recently_updated_days', String(filters.recently_updated_days))
          if (filters.recently_created_days)
            qs.set('recently_created_days', String(filters.recently_created_days))
          if (filters.min_comment_count)
            qs.set('min_comment_count', String(filters.min_comment_count))
          if (filters.min_participant_count)
            qs.set('min_participant_count', String(filters.min_participant_count))
          if (sort.sort_by) qs.set('sort_by', sort.sort_by)
          if (sort.sort_dir) qs.set('sort_dir', sort.sort_dir)
          // pagination
          if (allPagination?.limit) qs.set('limit', String(allPagination.limit))
          if (allPagination?.offset !== undefined) qs.set('offset', String(allPagination.offset))

          PolisNet.getAccessTokenSilentlySPA()
            .then((token) =>
              fetch(`/api/v3/all_conversations?${qs.toString()}`, {
                method: 'GET',
                headers: {
                  ...(token && { Authorization: `Bearer ${token}` })
                }
              })
            )
            .then((r) => r.json())
            .then((json) => {
              // API returns { conversations: [], pagination: {...} }
              setAllConversations(json?.conversations || [])
              setAllPagination(json?.pagination || null)
            })
            .catch((e) => setAllError(e))
            .finally(() => setAllLoading(false))
        }
      }
    }
  }, [
    isLoading,
    isAuthenticated,
    loading,
    conversations,
    activeView,
    superAdmin,
    allLoading,
    allConversations,
    dispatch
  ])

  useEffect(() => {
    // Listen for auth ready event
    const handleAuthReady = () => {
      loadConversationsIfNeeded()
    }

    window.addEventListener('polisAuthReady', handleAuthReady)

    if (isAuthenticated && !isLoading) {
      loadConversationsIfNeeded()

      return () => {
        window.removeEventListener('polisAuthReady', handleAuthReady)
      }
    }

    return () => {
      window.removeEventListener('polisAuthReady', handleAuthReady)
    }
  }, [loadConversationsIfNeeded, isAuthenticated, isLoading])

  const onNewClicked = (isActive = true) => {
    dispatch(handleCreateConversationSubmit(navigate, isActive))
  }

  const goToConversation = (conversation_id) => {
    return () => {
      if (location.pathname === 'other-conversations') {
        window.open(`${Url.urlPrefix}${conversation_id}`, '_blank')
        return
      }
      navigate(`/m/${conversation_id}`)
    }
  }

  const filterCheck = (c) => {
    let include = true

    if (c.participant_count < filterState.filterMinParticipantCount) {
      include = false
    }

    if (location.pathname === 'other-conversations') {
      // filter out conversations i do own
      include = !c.is_owner
    }

    if (location.pathname !== 'other-conversations' && !c.is_owner) {
      // if it's not other convos and i'm not the owner, don't show it
      // filter out convos i don't own
      include = false
    }

    return include
  }

  const err = activeView === 'all' ? allError : error

  const renderSwitcher = () => {
    if (!superAdmin) return null
    return (
      <div className="list-switcher">
        {/* eslint-disable-next-line jsx-a11y/click-events-have-key-events, jsx-a11y/no-static-element-interactions -- edge's click-only target, kept as edge's */}
        <span
          onClick={() => setActiveView('my')}
          className={activeView === 'my' ? 'list-switch list-switch-current' : 'list-switch'}>
          My Conversations
        </span>
        {/* eslint-disable-next-line jsx-a11y/click-events-have-key-events, jsx-a11y/no-static-element-interactions -- edge's click-only target, kept as edge's */}
        <span
          onClick={() => setActiveView('all')}
          className={activeView === 'all' ? 'list-switch list-switch-current' : 'list-switch'}>
          All Conversations
        </span>
      </div>
    )
  }

  const renderAllControls = () => {
    if (!(activeView === 'all' && superAdmin)) return null
    return (
      <div className="list-all">
        <div className="list-all-filters">
          <input
            className="admin-input"
            type="text"
            placeholder="Owner email contains..."
            value={filters.owner_email}
            onChange={(e) => setFilters((f) => ({ ...f, owner_email: e.target.value }))}
          />
          <select
            className="admin-input"
            value={filters.is_active}
            onChange={(e) =>
              setFilters((f) => ({
                ...f,
                is_active: e.target.value === '' ? '' : e.target.value === 'true'
              }))
            }>
            <option value="">All statuses</option>
            <option value="true">Active</option>
            <option value="false">Inactive</option>
          </select>
          <input
            className="admin-input"
            type="number"
            min="0"
            placeholder="Min comments"
            value={filters.min_comment_count}
            onChange={(e) => setFilters((f) => ({ ...f, min_comment_count: e.target.value }))}
          />
          <input
            className="admin-input"
            type="number"
            min="0"
            placeholder="Min participants"
            value={filters.min_participant_count}
            onChange={(e) => setFilters((f) => ({ ...f, min_participant_count: e.target.value }))}
          />
          <input
            className="admin-input"
            type="number"
            min="0"
            placeholder="Updated in last N days"
            value={filters.recently_updated_days}
            onChange={(e) => setFilters((f) => ({ ...f, recently_updated_days: e.target.value }))}
          />
          <input
            className="admin-input"
            type="number"
            min="0"
            placeholder="Created in last N days"
            value={filters.recently_created_days}
            onChange={(e) => setFilters((f) => ({ ...f, recently_created_days: e.target.value }))}
          />
          <select
            className="admin-input"
            value={sort.sort_by}
            onChange={(e) => setSort((s) => ({ ...s, sort_by: e.target.value }))}>
            <option value="updated">Sort: Updated</option>
            <option value="created">Sort: Created</option>
            <option value="participant_count">Sort: Participants</option>
            <option value="comment_count">Sort: Comments</option>
          </select>
          <select
            className="admin-input"
            value={sort.sort_dir}
            onChange={(e) => setSort((s) => ({ ...s, sort_dir: e.target.value }))}>
            <option value="desc">Descending</option>
            <option value="asc">Ascending</option>
          </select>
          <button
            className="admin-button admin-primary"
            onClick={() => {
              setAllConversations(null)
              loadConversationsIfNeeded()
            }}>
            Apply
          </button>
        </div>
        {allPagination ? (
          <Pagination
            pagination={allPagination}
            loading={allLoading}
            onPageChange={(newOffset, newLimit) => {
              setAllPagination((p) => ({ ...(p || {}), offset: newOffset, limit: newLimit }))
              setAllConversations(null)
              loadConversationsIfNeeded()
            }}
          />
        ) : null}
      </div>
    )
  }

  return (
    <div className="admin-list">
      <div className="list-head">
        <h3 className="list-heading">All Conversations</h3>
        {interstitialVisible && (
          <div className="list-prompt-backdrop">
            <div className="list-prompt">
              <button
                className="list-prompt-close"
                title="Close"
                aria-label="Close"
                onClick={() => {
                  onNewClicked()
                  setInterstitialVisible(false)
                }}>
                <svg
                  xmlns="http://www.w3.org/2000/svg"
                  width="24"
                  height="24"
                  fill="currentColor"
                  viewBox="0 0 24 24">
                  <path d="M19 6.41L17.59 5 12 10.59 6.41 5 5 6.41 10.59 12 5 17.59 6.41 19 12 13.41 17.59 19 19 17.59 13.41 12z" />
                </svg>
              </button>
              <h2 className="list-prompt-title">Introducing Polis 2: AI-Powered Insights</h2>
              <p className="list-prompt-lead">
                Unlock deeper understanding from your conversations with Polis 2, our advanced
                analytics, moderation, and AI reporting suite.
              </p>

              <div className="list-prompt-features">
                <div>
                  <h4>Advanced Statistical Analysis</h4>
                  {/* eslint-disable-next-line jsx-a11y/alt-text -- edge's image, which has no alt on edge */}
                  <img src="/bg_map.png" className="list-prompt-image" />
                  <p>
                    Go beyond opinion groups with interactive topic maps and advanced data
                    visualizations. See how ideas connect and identify key areas of contention and
                    consensus.
                  </p>
                </div>
                <div>
                  <h4>AI-Generated Reports</h4>
                  {/* eslint-disable-next-line jsx-a11y/alt-text -- edge's image, which has no alt on edge */}
                  <img src="/bg_collective.png" className="list-prompt-image" />
                  <p>
                    Let Polis 2 do the heavy lifting. Get AI-generated summaries, consensus
                    statements, and detailed reports on conversation dynamics and key topics.
                  </p>
                </div>
              </div>

              <div className="list-prompt-keys">
                <h4>Key Polis 2 Features:</h4>
                <ul>
                  <li>Conversation Summaries</li>
                  <li>Automated Topic Reporting</li>
                  <li>Identification of Consensus Statements</li>
                  <li>Divisive Comment Analysis</li>
                </ul>
              </div>

              <p className="list-prompt-upgrade">
                Ready to supercharge your analysis?
                <br />
                <a href="https://pro.pol.is/" target="_blank" rel="noopener noreferrer">
                  Upgrade to a Pro plan to access Polis 2.
                </a>
              </p>

              <div className="list-prompt-actions">
                <button
                  className="admin-button"
                  onClick={() => {
                    onNewClicked()
                    setInterstitialVisible(false)
                  }}>
                  Maybe Later
                </button>
                <button
                  className="admin-button admin-primary"
                  onClick={() => {
                    onNewClicked()
                    setInterstitialVisible(false)
                  }}>
                  Create Conversation
                </button>
              </div>
            </div>
          </div>
        )}
        <button className="admin-button admin-primary" onClick={() => setInterstitialVisible(true)}>
          Create new conversation
        </button>
      </div>
      {renderSwitcher()}
      {renderAllControls()}
      <div>
        <div className="list-state">
          {activeView === 'all'
            ? allLoading
              ? 'Loading conversations...'
              : null
            : loading
              ? 'Loading conversations...'
              : null}
        </div>
        {err ? <p className="admin-error">{'Error loading conversations.'}</p> : null}
        {activeView === 'all' && superAdmin ? (
          <div className="list-grid">
            {/* Headers for desktop table view */}
            <div className="list-grid-head">
              <span>Topic</span>
              <span className="list-num">Participants</span>
              <span className="list-num">Comments</span>
              <span className="list-num">Updated</span>
              <span className="list-num">Created</span>
              <span>Owner Email</span>
              <span className="list-mid">Status</span>
            </div>
            {/* Conversation list (cards on mobile, rows on desktop) */}
            {(allConversations || []).map((c) => (
              // eslint-disable-next-line jsx-a11y/click-events-have-key-events, jsx-a11y/no-static-element-interactions -- edge's click-only target, kept as edge's
              <div
                key={c.conversation_id}
                onClick={goToConversation(c.conversation_id)}
                className="list-grid-row">
                <div className="list-grid-topic">
                  <span className="list-label">Topic: </span>
                  {c.topic}
                </div>
                <div className="list-num">
                  <span className="list-label">Participants: </span>
                  {c.participant_count || 0}
                </div>
                <div className="list-num">
                  <span className="list-label">Comments: </span>
                  {c.comment_count || 0}
                </div>
                <div className="list-num list-faint">
                  <span className="list-label">Updated: </span>
                  {new Date(c.modified).toLocaleDateString('en-US', {
                    weekday: 'short',
                    year: 'numeric',
                    month: 'short',
                    day: 'numeric'
                  })}
                </div>
                <div className="list-num list-faint">
                  <span className="list-label">Created: </span>
                  {new Date(c.created).toLocaleDateString('en-US', {
                    weekday: 'short',
                    year: 'numeric',
                    month: 'short',
                    day: 'numeric'
                  })}
                </div>
                <div className="list-faint">
                  <span className="list-label">Owner: </span>
                  {c.owner_email || ''}
                </div>
                <div className="list-mid list-faint">{c.is_active ? 'Active' : 'Inactive'}</div>
              </div>
            ))}
          </div>
        ) : conversations ? (
          <div className="list-rows">
            {conversations.map((c, i) => {
              return filterCheck(c) ? (
                <Conversation
                  key={c.conversation_id}
                  c={c}
                  i={i}
                  goToConversation={goToConversation(c.conversation_id)}
                />
              ) : null
            })}
          </div>
        ) : null}
      </div>
    </div>
  )
}

export default Conversations
