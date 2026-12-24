// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

import PropTypes from 'prop-types'
import { useAuth } from 'react-oidc-context'
import { useLocation, useNavigate } from 'react-router'
import { useSelector, useDispatch } from 'react-redux'
import { useState, useEffect, useCallback, useRef } from 'react'

import { handleCreateConversationSubmit, populateConversationsStore } from '../../actions'
import { isSuperAdmin } from '../../util/auth'
import Conversation, { ListCount, ListDate, ListStatus, ListTitle, toDate } from './Conversation'
import Pagination from '../conversation-admin/Pagination'
import PolisNet, { isAuthReady } from '../../util/net'
import Url from '../../util/url'

const STATUS_FILTERS = [
  { value: 'all', label: 'All' },
  { value: 'open', label: 'Open' },
  { value: 'closed', label: 'Closed' }
]

const createdTime = (c) => toDate(c.created)?.getTime()

// Conversations with a missing value go last in either direction.
const compareValues = (a, b, direction) => {
  const aMissing = a === null || a === undefined
  const bMissing = b === null || b === undefined
  if (aMissing || bMissing) return Number(aMissing) - Number(bMissing)
  return direction === 'asc' ? a - b : b - a
}

const OWNER_SORTS = {
  newest: (a, b) => compareValues(createdTime(a), createdTime(b), 'desc'),
  oldest: (a, b) => compareValues(createdTime(a), createdTime(b), 'asc'),
  title: (a, b) => (a.topic || '').localeCompare(b.topic || ''),
  participants: (a, b) => compareValues(a.participant_count, b.participant_count, 'desc'),
  comments: (a, b) => compareValues(a.comment_count, b.comment_count, 'desc')
}

const NewConversationDialog = ({ onCreate, onDismiss }) => {
  const dialogRef = useRef(null)
  const [creating, setCreating] = useState(false)
  const [failed, setFailed] = useState(false)

  useEffect(() => {
    const dialog = dialogRef.current
    const opener = document.activeElement
    if (!dialog.open) {
      if (dialog.showModal) dialog.showModal()
      else dialog.setAttribute('open', '')
    }
    dialog.querySelector('[name="topic"]').focus()
    return () => {
      if (opener?.isConnected) opener.focus()
    }
  }, [])

  const submit = async (event) => {
    event.preventDefault()
    if (creating) return
    const fields = new FormData(event.currentTarget)
    setCreating(true)
    setFailed(false)
    try {
      await onCreate({
        topic: fields.get('topic').trim(),
        description: fields.get('description'),
        is_active: fields.has('open')
      })
    } catch {
      setCreating(false)
      setFailed(true)
    }
  }

  return (
    <dialog
      ref={dialogRef}
      className="list-dialog"
      aria-labelledby="list-dialog-title"
      onCancel={(event) => {
        if (creating) event.preventDefault()
      }}
      onClose={onDismiss}>
      <form onSubmit={submit}>
        <h2 id="list-dialog-title">New conversation</h2>
        <label className="list-field">
          Topic
          <input
            className="admin-input"
            name="topic"
            maxLength={1000}
            dir="auto"
            disabled={creating}
          />
        </label>
        <label className="list-field">
          Description
          <textarea
            className="admin-input"
            name="description"
            rows={5}
            maxLength={50000}
            dir="auto"
            disabled={creating}
          />
        </label>
        <label className="list-open">
          <input type="checkbox" name="open" defaultChecked disabled={creating} />
          Open for participation
        </label>
        {failed && (
          <p className="admin-error" role="alert">
            Could not create the conversation. Please try again.
          </p>
        )}
        <div className="list-dialog-actions">
          <button type="button" className="admin-button" onClick={onDismiss} disabled={creating}>
            Cancel
          </button>
          <button type="submit" className="admin-button admin-primary" disabled={creating}>
            {creating ? 'Creating…' : 'Create conversation'}
          </button>
        </div>
      </form>
    </dialog>
  )
}

NewConversationDialog.propTypes = {
  onCreate: PropTypes.func.isRequired,
  onDismiss: PropTypes.func.isRequired
}

const Conversations = () => {
  const dispatch = useDispatch()
  const location = useLocation()
  const navigate = useNavigate()
  const { isAuthenticated, isLoading } = useAuth()
  const { conversations, loading, error } = useSelector((state) => state.conversations)

  const userState = useSelector((state) => state.user)
  const superAdmin = isSuperAdmin(userState)

  const [creatingConversation, setCreatingConversation] = useState(false)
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

  // Search, status and order for the signed-in person's own list
  const [query, setQuery] = useState('')
  const [statusFilter, setStatusFilter] = useState('all')
  const [ownerSort, setOwnerSort] = useState('default')
  const [showDescriptions, setShowDescriptions] = useState(false)

  // Every request and every row of the privileged list depends on this check.
  const showAll = activeView === 'all' && superAdmin

  const loadConversationsIfNeeded = useCallback(() => {
    const authSystemReady = isAuthReady()

    if (!isLoading && isAuthenticated && authSystemReady) {
      if (!showAll) {
        if (!loading && !conversations && !error) {
          dispatch(populateConversationsStore())
        }
      } else if (!allLoading && !allConversations) {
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
            if (!Array.isArray(json?.conversations)) {
              // A refused request must not read as an empty list.
              setAllError(new Error('Unexpected response'))
            }
            setAllConversations(json?.conversations || [])
            setAllPagination(json?.pagination || null)
          })
          .catch((e) => {
            setAllError(e)
            // Do not trigger another load from the effect until the user retries.
            setAllConversations([])
          })
          .finally(() => setAllLoading(false))
      }
    }
  }, [
    isLoading,
    isAuthenticated,
    loading,
    conversations,
    error,
    showAll,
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

  const goToConversation = (conversation_id) => {
    return () => {
      if (location.pathname === 'other-conversations') {
        window.open(`${Url.urlPrefix}${conversation_id}`, '_blank')
        return
      }
      navigate(`/m/${conversation_id}`)
    }
  }

  const conversationHref = (conversation_id) =>
    location.pathname === 'other-conversations'
      ? `${Url.urlPrefix}${conversation_id}`
      : `/m/${conversation_id}`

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

  const err = showAll ? allError : error
  const listLoading = showAll ? allLoading : loading

  const setFilter = (name) => (e) => {
    const { value } = e.target
    setFilters((f) => ({ ...f, [name]: value }))
  }

  const clearOwnerFilters = () => {
    setQuery('')
    setStatusFilter('all')
  }

  const renderSwitcher = () => {
    if (!superAdmin) return null
    return (
      <div className="list-switcher" role="group" aria-label="Conversation list">
        <button type="button" aria-pressed={!showAll} onClick={() => setActiveView('my')}>
          My Conversations
        </button>
        <button type="button" aria-pressed={showAll} onClick={() => setActiveView('all')}>
          All Conversations
        </button>
      </div>
    )
  }

  const renderAllControls = () => (
    <>
      <form
        className="list-all-filters"
        onSubmit={(e) => {
          e.preventDefault()
          setAllPagination((p) => (p ? { ...p, offset: 0 } : p))
          setAllConversations(null)
        }}>
        <label>
          <span>Owner email contains</span>
          <input
            className="admin-input"
            type="text"
            value={filters.owner_email}
            onChange={setFilter('owner_email')}
          />
        </label>
        <label>
          <span>Status</span>
          <select
            className="admin-input"
            value={String(filters.is_active)}
            onChange={(e) => {
              const { value } = e.target
              setFilters((f) => ({ ...f, is_active: value === '' ? '' : value === 'true' }))
            }}>
            <option value="">All statuses</option>
            <option value="true">Active</option>
            <option value="false">Inactive</option>
          </select>
        </label>
        <label>
          <span>Min comments</span>
          <input
            className="admin-input"
            type="number"
            min="0"
            value={filters.min_comment_count}
            onChange={setFilter('min_comment_count')}
          />
        </label>
        <label>
          <span>Min participants</span>
          <input
            className="admin-input"
            type="number"
            min="0"
            value={filters.min_participant_count}
            onChange={setFilter('min_participant_count')}
          />
        </label>
        <label>
          <span>Updated in last N days</span>
          <input
            className="admin-input"
            type="number"
            min="0"
            value={filters.recently_updated_days}
            onChange={setFilter('recently_updated_days')}
          />
        </label>
        <label>
          <span>Created in last N days</span>
          <input
            className="admin-input"
            type="number"
            min="0"
            value={filters.recently_created_days}
            onChange={setFilter('recently_created_days')}
          />
        </label>
        <label>
          <span>Sort by</span>
          <select
            className="admin-input"
            value={sort.sort_by}
            onChange={(e) => {
              const { value } = e.target
              setSort((s) => ({ ...s, sort_by: value }))
            }}>
            <option value="updated">Updated</option>
            <option value="created">Created</option>
            <option value="participant_count">Participants</option>
            <option value="comment_count">Comments</option>
          </select>
        </label>
        <label>
          <span>Sort direction</span>
          <select
            className="admin-input"
            value={sort.sort_dir}
            onChange={(e) => {
              const { value } = e.target
              setSort((s) => ({ ...s, sort_dir: value }))
            }}>
            <option value="desc">Descending</option>
            <option value="asc">Ascending</option>
          </select>
        </label>
        <button type="submit" className="admin-button admin-primary" disabled={allLoading}>
          Apply
        </button>
      </form>
      {allPagination ? (
        <Pagination
          pagination={allPagination}
          loading={allLoading}
          onPageChange={(newOffset, newLimit) => {
            setAllPagination((p) => ({ ...(p || {}), offset: newOffset, limit: newLimit }))
            setAllConversations(null)
          }}
        />
      ) : null}
    </>
  )

  const renderAllTable = () => {
    if (!allConversations || allError) return null
    return (
      <table className="list-table list-table-all" aria-label="All Conversations">
        <thead>
          <tr>
            <th scope="col">Topic</th>
            <th scope="col" className="list-people">
              Participants
            </th>
            <th scope="col" className="list-comments">
              Comments
            </th>
            <th scope="col" className="list-date">
              Updated
            </th>
            <th scope="col" className="list-date">
              Created
            </th>
            <th scope="col" className="list-owner">
              Owner Email
            </th>
            <th scope="col" className="list-status">
              Status
            </th>
          </tr>
        </thead>
        <tbody>
          {allConversations.map((c) => (
            <tr key={c.conversation_id}>
              <th scope="row">
                <ListTitle
                  topic={c.topic}
                  href={conversationHref(c.conversation_id)}
                  onOpen={goToConversation(c.conversation_id)}
                />
              </th>
              <td className="list-people">
                <ListCount
                  value={c.participant_count}
                  singular="participant"
                  plural="participants"
                />
              </td>
              <td className="list-comments">
                <ListCount value={c.comment_count} singular="comment" plural="comments" />
              </td>
              <td className="list-date">
                <ListDate label="Updated" value={c.modified} />
              </td>
              <td className="list-date">
                <ListDate label="Created" value={c.created} />
              </td>
              <td className="list-owner">
                <span className="list-label">Owner: </span>
                {c.owner_email || '—'}
              </td>
              <td className="list-status">
                <ListStatus active={c.is_active} activeLabel="Active" inactiveLabel="Inactive" />
              </td>
            </tr>
          ))}
          {allConversations.length === 0 ? (
            <tr>
              <td className="list-none" colSpan={7}>
                No conversations match.
              </td>
            </tr>
          ) : null}
        </tbody>
      </table>
    )
  }

  const renderOwnerList = () => {
    if (!conversations) return null

    const owned = conversations.filter(filterCheck)
    if (owned.length === 0) {
      return listLoading ? null : <p className="list-empty">No conversations yet.</p>
    }

    // The comments column appears only when the server sends comment counts.
    const showComments = owned.some((c) => typeof c.comment_count === 'number')
    const search = query.trim().toLowerCase()
    const shown = owned.filter((c) => {
      if (statusFilter === 'open' && c.is_active !== true) return false
      if (statusFilter === 'closed' && c.is_active !== false) return false
      return (
        !search || [c.topic, c.description].some((text) => text?.toLowerCase().includes(search))
      )
    })
    // Without a chosen sort, keep the order the server sent.
    if (OWNER_SORTS[ownerSort]) shown.sort(OWNER_SORTS[ownerSort])

    const countText =
      shown.length === owned.length ? owned.length : `${shown.length} of ${owned.length}`

    return (
      <>
        <div className="list-tools">
          <label className="list-search">
            <span className="admin-sr-only">Search conversations</span>
            <input
              className="admin-input"
              type="search"
              placeholder="Search conversations"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
            />
          </label>
          <div className="list-filters" role="group" aria-label="Filter by status">
            {STATUS_FILTERS.map(({ value, label }) => (
              <button
                key={value}
                type="button"
                className="admin-button"
                aria-pressed={statusFilter === value}
                onClick={() => setStatusFilter(value)}>
                {label}
              </button>
            ))}
          </div>
          <label className="list-sort">
            <span className="admin-sr-only">Sort conversations</span>
            <select
              className="admin-input"
              value={ownerSort}
              onChange={(e) => setOwnerSort(e.target.value)}>
              <option value="default">Sort by</option>
              <option value="newest">Newest</option>
              <option value="oldest">Oldest</option>
              <option value="title">Title</option>
              <option value="participants">Most participants</option>
              {showComments ? <option value="comments">Most comments</option> : null}
            </select>
          </label>
        </div>
        <table className="list-table list-table-owned" aria-label="My Conversations">
          <thead>
            <tr>
              <th scope="col">
                <div className="list-count">
                  <span role="status">
                    {`${countText} ${owned.length === 1 ? 'conversation' : 'conversations'}`}
                  </span>
                  {shown.some((c) => c.description) && (
                    <button
                      type="button"
                      className="admin-link"
                      onClick={() => setShowDescriptions((visible) => !visible)}>
                      {showDescriptions ? 'Hide descriptions' : 'Show descriptions'}
                    </button>
                  )}
                  {search || statusFilter !== 'all' ? (
                    <button type="button" className="admin-link" onClick={clearOwnerFilters}>
                      Clear filters
                    </button>
                  ) : null}
                </div>
              </th>
              <th scope="col" className="list-people">
                Participants
              </th>
              {showComments ? (
                <th scope="col" className="list-comments">
                  Comments
                </th>
              ) : null}
              <th scope="col" className="list-status">
                Status
              </th>
              <th scope="col" className="list-date">
                Created
              </th>
            </tr>
          </thead>
          <tbody>
            {shown.map((c) => (
              <Conversation
                key={c.conversation_id}
                c={c}
                href={conversationHref(c.conversation_id)}
                goToConversation={goToConversation(c.conversation_id)}
                showComments={showComments}
                showDescription={showDescriptions}
              />
            ))}
            {shown.length === 0 ? (
              <tr>
                <td className="list-none" colSpan={showComments ? 5 : 4}>
                  No conversations match.
                </td>
              </tr>
            ) : null}
          </tbody>
        </table>
      </>
    )
  }

  return (
    <main className="admin-list">
      <div className="list-head">
        <h1>Conversations</h1>
        <button
          type="button"
          className="admin-button admin-primary"
          onClick={() => setCreatingConversation(true)}>
          New conversation
        </button>
      </div>
      {creatingConversation ? (
        <NewConversationDialog
          onCreate={async (fields) => {
            await dispatch(handleCreateConversationSubmit(navigate, fields))
            setCreatingConversation(false)
          }}
          onDismiss={() => setCreatingConversation(false)}
        />
      ) : null}
      {renderSwitcher()}
      {showAll ? renderAllControls() : null}
      <p className="list-state" role="status">
        {listLoading ? 'Loading conversations...' : null}
      </p>
      {err ? (
        <p className="admin-error" role="alert">
          Error loading conversations.{' '}
          <button
            type="button"
            className="admin-link"
            onClick={() =>
              showAll ? setAllConversations(null) : dispatch(populateConversationsStore())
            }>
            Try again
          </button>
        </p>
      ) : null}
      {showAll ? renderAllTable() : renderOwnerList()}
    </main>
  )
}

export default Conversations
