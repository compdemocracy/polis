// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

import { Routes, Route, Link, useParams, useLocation } from 'react-router'
import { useAuth } from 'react-oidc-context'
import { useEffect, useState } from 'react'
import { useSelector, useDispatch } from 'react-redux'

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
  const conversationData = useConversationData()
  const userContext = useUser()
  const polis2Access = usePolis2Access()

  const [permissionState, setPermissionState] = useState('CHECKING') // CHECKING, PERMITTED, DENIED

  useEffect(() => {
    // This effect determines the user's permission level for the conversation.
    // It runs when the user or conversation changes, or when the metadata loads.
    // It's "sticky": once permission is PERMITTED or DENIED, it won't change
    // until the user or conversation_id changes, avoiding flicker from
    // optimistic updates.

    if (conversationData.loading || !conversationData || !userContext.user) {
      // Not ready to check permissions yet.
      return
    }

    if (permissionState === 'CHECKING') {
      const hasPermission = checkConvoPermissions(userContext, conversationData)
      setPermissionState(hasPermission ? 'PERMITTED' : 'DENIED')
    }
  }, [userContext, conversationData, permissionState])

  useEffect(() => {
    // Reset permission check when conversation changes
    setPermissionState('CHECKING')
  }, [params.conversation_id])

  const url = location.pathname.split('/')[3]
  const baseUrl = `/m/${params.conversation_id}`

  const renderContent = () => {
    switch (permissionState) {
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
      {/* Conversation Navigation */}
      <div className="nav-side">
        <nav className="admin-nav" aria-label="Conversation">
          <div className="nav-list">
            <div className="nav-item">
              <Link className="nav-link" to={`/`}>
                All
              </Link>
            </div>
            <div className="nav-item">
              <Link className={url ? 'nav-link' : 'nav-link nav-link-current'} to={baseUrl}>
                Configure
              </Link>
            </div>
            <div className="nav-item">
              <Link
                className={url === 'share' ? 'nav-link nav-link-current' : 'nav-link'}
                to={`${baseUrl}/share`}>
                Distribute
              </Link>
            </div>
            <div className="nav-item">
              <Link
                className={url === 'comments' ? 'nav-link nav-link-current' : 'nav-link'}
                data-testid="moderate-comments"
                to={`${baseUrl}/comments`}>
                Moderate
              </Link>
            </div>
            <div className="nav-item">
              <Link
                className={url === 'stats' ? 'nav-link nav-link-current' : 'nav-link'}
                to={`${baseUrl}/stats`}>
                Monitor
              </Link>
            </div>
            <div className="nav-item">
              <Link
                className={url === 'reports' ? 'nav-link nav-link-current' : 'nav-link'}
                to={`${baseUrl}/reports`}>
                Reports
              </Link>
            </div>
            {/* <div className="nav-item">
              <Link
                className={url === 'topics' ? 'nav-link nav-link-current' : 'nav-link'}
                data-test-id="moderate-topics"
                to={`${baseUrl}/topics`}>
                Topic Mod
              </Link>
            </div> */}
            <div className="nav-item">
              <Link
                className={url === 'invite-tree' ? 'nav-link nav-link-current' : 'nav-link'}
                to={`${baseUrl}/invite-tree`}>
                Invite Tree
              </Link>
            </div>
            {conversationData?.treevite_enabled && (
              <div className="nav-item">
                <Link
                  className={url === 'invite-codes' ? 'nav-link nav-link-current' : 'nav-link'}
                  to={`${baseUrl}/invite-codes`}>
                  Invite Codes
                </Link>
              </div>
            )}
            {polis2Access === POLIS2_YES && (
              <div className="nav-item">
                <Link
                  className={url === 'participants' ? 'nav-link nav-link-current' : 'nav-link'}
                  to={`${baseUrl}/participants`}>
                  Participants
                </Link>
              </div>
            )}
            {polis2Access === POLIS2_YES && (
              <div className="nav-item">
                <Link
                  className={url === 'import' ? 'nav-link nav-link-current' : 'nav-link'}
                  to={`${baseUrl}/import`}>
                  Import
                </Link>
              </div>
            )}
          </div>
        </nav>
      </div>
      {/* Content Area */}
      <div className="nav-main">{renderContent()}</div>
    </div>
  )
}

const ConversationAdminContainer = () => {
  const dispatch = useDispatch()
  const params = useParams()
  const { isAuthenticated } = useAuth()
  const conversationData = useSelector((state) => state.conversationData)

  const loadConversationData = () => {
    dispatch(populateConversationDataStore(params.conversation_id))
  }

  const resetMetadata = () => {
    dispatch(resetMetadataStore())
  }

  useEffect(() => {
    if (!conversationData.loading && isAuthenticated) {
      loadConversationData()
    }
  }, [isAuthenticated])

  useEffect(() => {
    return () => {
      resetMetadata()
    }
  }, [])

  useEffect(() => {
    if (params.conversation_id) {
      loadConversationData()
    }
  }, [params.conversation_id])

  return (
    <ConversationDataProvider>
      <ConversationAdmin />
    </ConversationDataProvider>
  )
}

export default ConversationAdminContainer
