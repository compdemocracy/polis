// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

import { Routes, Route, Link, useParams, useLocation } from 'react-router'
import { useAuth } from 'react-oidc-context'
import { useEffect, useState } from 'react'
import { useDispatch } from 'react-redux'

import { checkConvoPermissions, useUser } from '../../util/auth'
import { POLIS2_YES, usePolis2Access } from '../../util/polis2Access'
import { populateConversationDataStore, resetMetadataStore } from '../../actions'
import { ConversationDataProvider, useConversationData } from '../../util/conversation_data'
import ConversationConfig from './ConversationConfig'
import BYODConfig from './BYODConfig'
import ConversationStats from './stats'
import InviteCodes from './InviteCodes'
import InviteTree from './InviteTree'
import ModerateComments from './comment-moderation/'
import NoPermission from './NoPermission'
import ParticipantManagement from './ParticipantManagement'
import Reports from './report/Reports'
import ShareAndEmbed from './ShareAndEmbed'
import Spinner from '../framework/Spinner'
import TopicModeration from './topic-moderation/'

const ConversationAdmin = () => {
  const params = useParams()
  const location = useLocation()
  const dispatch = useDispatch()
  const conversationData = useConversationData()
  const isCurrent = conversationData?.conversation_id === params.conversation_id
  const loadFailed = isCurrent && conversationData.loadFailed
  const userContext = useUser()
  const polis2Access = usePolis2Access()

  const [permissionState, setPermissionState] = useState('CHECKING') // CHECKING, PERMITTED, DENIED

  useEffect(() => {
    // This effect determines the user's permission level for the conversation.
    // It runs when the user or conversation changes, or when the metadata loads.
    // It's "sticky": once permission is PERMITTED or DENIED, it won't change
    // until the user or conversation_id changes, avoiding flicker from
    // optimistic updates.

    if (!isCurrent || loadFailed || conversationData.loading || !userContext.user) {
      // Not ready to check permissions yet.
      return
    }

    if (permissionState === 'CHECKING') {
      const hasPermission = checkConvoPermissions(userContext, conversationData)
      setPermissionState(hasPermission ? 'PERMITTED' : 'DENIED')
    }
  }, [isCurrent, loadFailed, userContext, conversationData, permissionState])

  const url = location.pathname.split('/')[3]
  const baseUrl = `/m/${params.conversation_id}`

  // The name and state appear only once access is confirmed, and only when the
  // loaded data belongs to the conversation in the address.
  const showConversation = isCurrent && permissionState === 'PERMITTED'

  const topic = conversationData?.topic?.trim()
  const shortName = topic?.split(/:\s+/)[0] || conversationData?.conversation_id

  // Topic moderation has a route below but no link here.
  const sections = [
    { label: 'Configure', path: '' },
    { label: 'Distribute', path: 'share' },
    { label: 'Moderate', path: 'comments', testId: 'moderate-comments' },
    { label: 'Monitor', path: 'stats' },
    { label: 'Reports', path: 'reports' },
    { label: 'Invite Tree', path: 'invite-tree' },
    isCurrent &&
      conversationData?.treevite_enabled && { label: 'Invite Codes', path: 'invite-codes' },
    polis2Access === POLIS2_YES && { label: 'Participants', path: 'participants' },
    polis2Access === POLIS2_YES && { label: 'Import', path: 'import' }
  ].filter(Boolean)

  const renderContent = () => {
    if (loadFailed) {
      if (conversationData.error?.status === 403) return <NoPermission />
      return (
        <div className="nav-checking">
          <p className="admin-error" role="alert">
            Could not load this conversation.
          </p>
          <button
            type="button"
            className="admin-link"
            onClick={() => dispatch(populateConversationDataStore(params.conversation_id))}>
            Try again
          </button>
        </div>
      )
    }
    switch (isCurrent ? permissionState : 'CHECKING') {
      case 'CHECKING':
        return (
          <div className="nav-checking">
            <Spinner />
          </div>
        )
      case 'DENIED':
        return <NoPermission />
      case 'PERMITTED':
        return (
          <Routes>
            <Route path="/" element={<ConversationConfig />} />
            <Route path="share" element={<ShareAndEmbed />} />
            <Route path="reports/*" element={<Reports />} />
            <Route path="comments/*" element={<ModerateComments />} />
            <Route path="stats" element={<ConversationStats />} />
            <Route path="import" element={<BYODConfig />} />
            <Route
              path="topics/*"
              element={
                <TopicModeration
                  conversation_id={params.conversation_id}
                  baseUrl={`${baseUrl}/topics`}
                  location={location}
                />
              }
            />
            <Route path="invite-tree" element={<InviteTree />} />
            <Route path="invite-codes" element={<InviteCodes />} />
            {polis2Access === POLIS2_YES && (
              <Route path="participants" element={<ParticipantManagement />} />
            )}
          </Routes>
        )
      default:
        return null
    }
  }

  return (
    <div className="admin-width nav-layout">
      <div className="nav-side">
        <div className="nav-context">
          {showConversation && (
            <>
              <p className="nav-name" title={topic} dir="auto">
                {shortName}
              </p>
              {typeof conversationData.is_active === 'boolean' && (
                <p className="nav-state">{conversationData.is_active ? 'Open' : 'Closed'}</p>
              )}
            </>
          )}
        </div>
        <nav className="admin-nav" aria-label="Conversation">
          <ul className="nav-list">
            {sections.map(({ label, path, testId }) => (
              <li key={label}>
                <Link
                  className="nav-link"
                  aria-current={(url || '') === path ? 'page' : undefined}
                  data-testid={testId}
                  to={path ? `${baseUrl}/${path}` : baseUrl}>
                  {label}
                </Link>
              </li>
            ))}
          </ul>
        </nav>
      </div>
      <main className="nav-main" aria-busy={!loadFailed && permissionState === 'CHECKING'}>
        {renderContent()}
      </main>
    </div>
  )
}

const ConversationAdminContainer = () => {
  const dispatch = useDispatch()
  const params = useParams()
  const { isAuthenticated } = useAuth()
  const { conversation_id } = params

  useEffect(() => {
    if (isAuthenticated && conversation_id) {
      dispatch(populateConversationDataStore(conversation_id))
    }
  }, [dispatch, isAuthenticated, conversation_id])

  useEffect(
    () => () => {
      dispatch(resetMetadataStore())
    },
    [dispatch]
  )

  return (
    <ConversationDataProvider>
      <ConversationAdmin key={conversation_id} />
    </ConversationDataProvider>
  )
}

export default ConversationAdminContainer
