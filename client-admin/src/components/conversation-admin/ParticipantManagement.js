import { useParams } from 'react-router'
import { useEffect, useMemo, useState } from 'react'
import { useDispatch } from 'react-redux'

import {
  possibleSettingValues,
  settingValue,
  useConversationData
} from '../../util/conversation_data'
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
  // Known only once the allow list has been opened and loaded.
  const [allowListTotal, setAllowListTotal] = useState(null)

  const useXidAllowList = Boolean(settingValue(conversationData, 'use_xid_whitelist'))
  // The allow list stays in force until a change to it is saved, so the XID
  // requirement is locked while the saved value or any requested value is on.
  const allowListInForce = possibleSettingValues(conversationData, 'use_xid_whitelist').some(
    Boolean
  )
  // An allow list requires an XID even when the standalone switch is off.
  const xidRequired = allowListInForce || Boolean(settingValue(conversationData, 'xid_required'))
  const [activeTab, setActiveTab] = useState('inUse') // 'inUse' | 'allowList'

  const hasError = (field) => Boolean(conversationData?.saveErrors?.[field])
  const errorFor = (field) =>
    hasError(field) ? (
      <p
        id={`people-${field}-error`}
        className="people-setting-note people-setting-error"
        data-testid={`${field}_error`}
        role="alert">
        {settingErrorMessage(conversationData.saveErrors[field])}
      </p>
    ) : null

  const requiredDescription =
    [
      allowListInForce && 'people-xid_required-note',
      hasError('xid_required') && 'people-xid_required-error'
    ]
      .filter(Boolean)
      .join(' ') || undefined

  const handleXidAllowListToggle = (event) => {
    const newValue = event.target.checked
    dispatch(handleConversationDataUpdate(conversationData, 'use_xid_whitelist', newValue))
  }

  const handleXidRequiredToggle = (event) => {
    if (allowListInForce) return
    const newValue = event.target.checked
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
    setAllowListTotal(null)
    if (conversationId) {
      loadXids(0)
    }
  }, [conversationId])

  const handlePageChange = (newOffset) => {
    loadXids(newOffset)
  }

  const renderTab = (tab, label, total) => (
    <button
      type="button"
      className="people-tab"
      aria-pressed={activeTab === tab}
      onClick={() => setActiveTab(tab)}>
      {label}
      {total != null && (
        <>
          {' '}
          <span className="people-count">{total}</span>
        </>
      )}
    </button>
  )

  return (
    <div className="admin-people">
      <header className="admin-title">
        <h1>Participants</h1>
      </header>
      <p className="admin-muted people-intro">
        External IDs (XIDs) for conversation {conversationId}.
      </p>

      <div className="people-settings">
        <div className="people-setting">
          <input
            type="checkbox"
            id="people-xid_required"
            data-testid="xid_required"
            checked={xidRequired}
            onChange={handleXidRequiredToggle}
            disabled={allowListInForce}
            aria-describedby={requiredDescription}
          />
          <div className="people-setting-text">
            <label htmlFor="people-xid_required">XID Required to Vote</label>
            {allowListInForce && (
              <p id="people-xid_required-note" className="people-setting-note">
                Required because XID Allow List is enabled.
              </p>
            )}
            {errorFor('xid_required')}
          </div>
        </div>

        <div className="people-setting">
          <input
            type="checkbox"
            id="people-use_xid_whitelist"
            data-testid="use_xid_whitelist"
            checked={useXidAllowList}
            onChange={handleXidAllowListToggle}
            aria-describedby={
              hasError('use_xid_whitelist') ? 'people-use_xid_whitelist-error' : undefined
            }
          />
          <div className="people-setting-text">
            <label htmlFor="people-use_xid_whitelist">Use XID Allow List</label>
            {errorFor('use_xid_whitelist')}
          </div>
        </div>
      </div>

      <div className="people-lists">
        <div className="people-tabs" role="group" aria-label="Participant lists">
          {renderTab('inUse', 'XIDs in Use', pagination?.total)}
          {renderTab('allowList', 'XIDs Allowed', allowListTotal)}
        </div>

        {activeTab === 'inUse' && loading && !xids.length ? (
          <div className="people-loading">
            <Spinner />
          </div>
        ) : activeTab === 'inUse' && error ? (
          <p className="admin-error people-message" role="alert">
            {error}
          </p>
        ) : activeTab === 'inUse' && xids.length === 0 ? (
          <p className="people-empty">No XIDs found for this conversation.</p>
        ) : activeTab === 'inUse' ? (
          <>
            <XidsInUseTable xids={xids} conversationId={conversationId} />
            <Pagination pagination={pagination} onPageChange={handlePageChange} loading={loading} />
          </>
        ) : (
          <XidAllowListTable conversationId={conversationId} onTotalChange={setAllowListTotal} />
        )}
      </div>
    </div>
  )
}

export default ParticipantManagement
