import { useParams } from 'react-router'
import { useEffect, useMemo, useState } from 'react'
import { useDispatch } from 'react-redux'

import { useConversationData } from '../../util/conversation_data'
import { handleConversationDataUpdate } from '../../actions'
import Pagination from './Pagination'
import XidsInUseTable from './ParticipantManagement/XidsInUseTable.js'
import XidAllowListTable from './ParticipantManagement/XidAllowListTable.js'
import PolisNet from '../../util/net'
import Spinner from '../framework/Spinner'

const XID_ALLOW_LIST_FIXED = 'polis_err_xid_whitelist_fixed_after_start'

// The words for a refused settings change. The one refusal the owner can act on
// gets its own sentence; any other failure gets a plain one with no detail.
export const settingErrorMessage = (error) => {
  if (!error) return null
  if (error.status === 409 && String(error.responseText || '').includes(XID_ALLOW_LIST_FIXED)) {
    return "This setting can't change once participants have joined. Start a new conversation to use a different setting."
  }
  return "Couldn't save this change."
}

const ParticipantManagement = () => {
  const params = useParams()
  const conversationData = useConversationData()
  const dispatch = useDispatch()
  const conversationId = useMemo(
    () => conversationData?.conversation_id || params.conversation_id,
    [conversationData?.conversation_id, params.conversation_id]
  )

  const [xids, setXids] = useState([])
  const [pagination, setPagination] = useState(null)
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState(null)
  const [limit] = useState(50)

  const useXidAllowList = Boolean(conversationData?.use_xid_whitelist)
  const xidRequired = Boolean(conversationData?.xid_required)
  const [activeTab, setActiveTab] = useState('inUse') // 'inUse' | 'allowList'

  // The setting last changed from this screen; a refused update is shown under
  // it. The store clears the error when the next update starts.
  const [changedSetting, setChangedSetting] = useState(null)
  const settingError = settingErrorMessage(conversationData?.error)
  const errorFor = (field) =>
    changedSetting === field && settingError ? (
      <span data-testid={`${field}_error`} className="people-setting-note people-setting-error">
        {settingError}
      </span>
    ) : null

  const handleXidAllowListToggle = () => {
    const newValue = !useXidAllowList
    setChangedSetting('use_xid_whitelist')
    dispatch(handleConversationDataUpdate(conversationData, 'use_xid_whitelist', newValue))
  }

  const handleXidRequiredToggle = () => {
    const newValue = !xidRequired
    setChangedSetting('xid_required')
    dispatch(handleConversationDataUpdate(conversationData, 'xid_required', newValue))
  }

  const loadXids = async (newOffset = 0) => {
    if (!conversationId) return
    setLoading(true)
    setError(null)

    try {
      const res = await PolisNet.polisGet('/api/v3/xids', {
        conversation_id: conversationId,
        limit,
        offset: newOffset
      })

      setXids(res?.xids || [])
      setPagination(res?.pagination || null)
    } catch (e) {
      setError(e?.responseText || e?.message || 'Failed to load XIDs')
    } finally {
      setLoading(false)
    }
  }

  useEffect(() => {
    if (conversationId) {
      loadXids(0)
    }
  }, [conversationId])

  const handlePageChange = (newOffset) => {
    loadXids(newOffset)
  }

  return (
    <div className="admin-people">
      <div className="admin-title">
        <h3>Participants</h3>
      </div>
      <p className="admin-muted people-intro">
        External IDs (XIDs) for conversation {conversationId}.
      </p>

      <div className="people-settings">
        <div className="people-setting">
          <div className="people-setting-box">
            <input
              type="checkbox"
              data-testid="xid_required"
              checked={xidRequired}
              onChange={handleXidRequiredToggle}
              disabled={useXidAllowList}
            />
          </div>
          <div className="people-setting-text">
            <span className="people-setting-name">XID Required to Vote</span>
            {useXidAllowList && (
              <span className="people-setting-note">
                Required because XID Allow List is enabled.
              </span>
            )}
            {errorFor('xid_required')}
          </div>
        </div>

        <div className="people-setting">
          <div className="people-setting-box">
            <input
              type="checkbox"
              data-testid="use_xid_whitelist"
              checked={useXidAllowList}
              onChange={handleXidAllowListToggle}
            />
          </div>
          <div className="people-setting-text">
            <span className="people-setting-name">Use XID Allow List</span>
            {errorFor('use_xid_whitelist')}
          </div>
        </div>
      </div>

      <div className="people-lists">
        {/* Tab controls */}
        <div className="people-tabs" role="group" aria-label="Participant lists">
          <button
            className={activeTab === 'inUse' ? 'people-tab people-tab-current' : 'people-tab'}
            onClick={() => setActiveTab('inUse')}>
            XIDs in Use
          </button>
          <button
            className={activeTab === 'allowList' ? 'people-tab people-tab-current' : 'people-tab'}
            onClick={() => setActiveTab('allowList')}>
            XIDs Allowed
          </button>
        </div>

        {activeTab === 'inUse' && loading && !xids.length ? (
          <Spinner />
        ) : activeTab === 'inUse' && error ? (
          <p className="admin-error people-message">{error}</p>
        ) : activeTab === 'inUse' && xids.length === 0 ? (
          <p className="people-empty">No XIDs found for this conversation.</p>
        ) : activeTab === 'inUse' ? (
          <>
            <XidsInUseTable xids={xids} conversationId={conversationId} />
            <Pagination pagination={pagination} onPageChange={handlePageChange} loading={loading} />
          </>
        ) : (
          <XidAllowListTable conversationId={conversationId} />
        )}
      </div>
    </div>
  )
}

export default ParticipantManagement
