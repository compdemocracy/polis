import { useEffect, useMemo, useState } from 'react'
import { useParams } from 'react-router'

import { useConversationData } from '../../util/conversation_data'
import Pagination from './Pagination'
import PolisNet from '../../util/net'
import Spinner from '../framework/Spinner'

const InviteCodes = () => {
  const params = useParams()
  const conversationData = useConversationData()
  const enabled = Boolean(conversationData?.treevite_enabled)
  const conversationId = useMemo(
    () => conversationData?.conversation_id || params.conversation_id,
    [conversationData?.conversation_id, params.conversation_id]
  )

  const [invites, setInvites] = useState([])
  const [pagination, setPagination] = useState(null)
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState(null)
  const [downloadLoading, setDownloadLoading] = useState(false)

  // Filtering and pagination state
  const [waveFilter, setWaveFilter] = useState('')
  const [statusFilter, setStatusFilter] = useState('')
  const [limit] = useState(50)
  const [offset, setOffset] = useState(0)

  // Available waves for filter dropdown
  const [availableWaves, setAvailableWaves] = useState([])

  const loadInvites = async (newOffset = offset, resetOffset = false) => {
    if (!conversationId) return
    setLoading(true)
    setError(null)

    const actualOffset = resetOffset ? 0 : newOffset

    try {
      const params = {
        conversation_id: conversationId,
        limit,
        offset: actualOffset
      }

      if (waveFilter) params.wave_id = parseInt(waveFilter)
      if (statusFilter !== '') params.status = parseInt(statusFilter)

      const res = await PolisNet.polisGet('/api/v3/treevite/invites', params)

      setInvites(res?.invites || [])
      setPagination(res?.pagination || null)
      if (resetOffset) setOffset(0)
      else setOffset(actualOffset)
    } catch (e) {
      setError(e?.responseText || e?.message || 'Failed to load invite codes')
    } finally {
      setLoading(false)
    }
  }

  const loadWaves = async () => {
    if (!conversationId) return
    try {
      const res = await PolisNet.polisGet('/api/v3/treevite/waves', {
        conversation_id: conversationId
      })
      setAvailableWaves(Array.isArray(res) ? res : [])
    } catch {
      // Silently fail - waves are just for filtering
    }
  }

  useEffect(() => {
    if (enabled) {
      loadWaves()
      loadInvites(0, true)
    }
  }, [enabled, conversationId])

  useEffect(() => {
    if (enabled) {
      loadInvites(0, true)
    }
  }, [waveFilter, statusFilter])

  const handlePageChange = (newOffset) => {
    loadInvites(newOffset)
  }

  const handleClearFilters = () => {
    setWaveFilter('')
    setStatusFilter('')
  }

  const getStatusText = (status) => {
    switch (status) {
      case 0:
        return 'Unused'
      case 1:
        return 'Used'
      case 2:
        return 'Revoked'
      case 3:
        return 'Expired'
      default:
        return `Status ${status}`
    }
  }

  const getStatusColor = (status) => {
    switch (status) {
      case 0:
        return 'success'
      case 1:
        return 'info'
      case 2:
        return 'error'
      case 3:
        return 'warning'
      default:
        return 'gray'
    }
  }

  const handleDownloadCsv = async () => {
    if (!conversationId) return
    try {
      setDownloadLoading(true)
      const token = await PolisNet.getAccessTokenSilentlySPA()

      const url = `/api/v3/treevite/invites/csv?conversation_id=${encodeURIComponent(
        conversationId
      )}`

      const res = await fetch(url, {
        method: 'GET',
        headers: {
          ...(token && { Authorization: `Bearer ${token}` })
        }
      })

      if (!res.ok) {
        const msg = await res.text()
        throw new Error(msg || `Failed to download CSV (status ${res.status})`)
      }

      const blob = await res.blob()
      const blobUrl = window.URL.createObjectURL(blob)
      const a = document.createElement('a')
      const ts = new Date().toISOString().replace(/[:.]/g, '-')
      a.href = blobUrl
      a.download = `treevite_invites_${conversationId}_${ts}.csv`
      document.body.appendChild(a)
      a.click()
      a.remove()
      window.URL.revokeObjectURL(blobUrl)
    } catch (e) {
      // Keep errors local to the action to avoid hiding the table
      alert(e?.message || 'Failed to download CSV')
    } finally {
      setDownloadLoading(false)
    }
  }

  return (
    <div className="admin-codes">
      <div className="admin-title">
        <h3>Invite Codes</h3>
      </div>

      {!enabled ? (
        <p className="codes-message">
          Invite Tree is not enabled. To use this feature, enable Invite Tree in the Conversation
          Configure options.
        </p>
      ) : (
        <>
          <div className="codes-context">
            <p className="admin-muted">
              These are the invite codes for the owner of this conversation.
            </p>
            <button
              className="admin-button"
              onClick={handleDownloadCsv}
              disabled={!conversationId || downloadLoading}>
              {downloadLoading ? 'Preparing…' : 'Download CSV'}
            </button>
          </div>

          {/* Filters */}
          <div className="codes-tools">
            <span className="codes-tools-title">Filters</span>
            <div className="codes-filters">
              <div className="codes-filter">
                <span className="codes-caption">Wave</span>
                <select
                  className="admin-input"
                  value={waveFilter}
                  onChange={(e) => setWaveFilter(e.target.value)}>
                  <option value="">All waves</option>
                  {availableWaves.map((wave) => (
                    <option key={wave.id} value={wave.id}>
                      Wave {wave.wave}
                    </option>
                  ))}
                </select>
              </div>

              <div className="codes-filter">
                <span className="codes-caption">Status</span>
                <select
                  className="admin-input"
                  value={statusFilter}
                  onChange={(e) => setStatusFilter(e.target.value)}>
                  <option value="">All statuses</option>
                  <option value="0">Unused</option>
                  <option value="1">Used</option>
                  <option value="2">Revoked</option>
                  <option value="3">Expired</option>
                </select>
              </div>

              {(waveFilter || statusFilter !== '') && (
                <button className="admin-link codes-clear" onClick={handleClearFilters}>
                  Clear Filters
                </button>
              )}
            </div>
          </div>

          {loading ? (
            <Spinner />
          ) : error ? (
            <p className="admin-error codes-message">{String(error)}</p>
          ) : invites.length > 0 ? (
            <div>
              <p className="codes-count">
                {pagination?.total
                  ? `Found ${pagination.total} invite code${pagination.total !== 1 ? 's' : ''}:`
                  : `Found ${invites.length} invite code${invites.length !== 1 ? 's' : ''}:`}
              </p>
              <table className="codes-table" aria-label="Invite codes">
                <thead>
                  <tr>
                    <th className="codes-col-code">Code</th>
                    <th className="codes-col-wave">Wave</th>
                    <th className="codes-col-status">Status</th>
                    <th>Used At</th>
                  </tr>
                </thead>
                <tbody>
                  {invites.map((invite) => (
                    <tr
                      key={invite.id}
                      className={`codes-row codes-row-${getStatusColor(invite.status)}`}>
                      <td className="codes-code">{invite.invite_code}</td>
                      <td>{invite.wave || 'N/A'}</td>
                      <td className="codes-status">{getStatusText(invite.status)}</td>
                      <td className="codes-used">
                        {invite.invite_used_at
                          ? new Date(invite.invite_used_at).toLocaleString()
                          : '—'}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>

              <Pagination
                pagination={pagination}
                onPageChange={handlePageChange}
                loading={loading}
              />
            </div>
          ) : (
            <p className="codes-message codes-empty">
              No invite codes found. Create waves in the Invite Tree section to generate codes.
            </p>
          )}
        </>
      )}
    </div>
  )
}

export default InviteCodes
