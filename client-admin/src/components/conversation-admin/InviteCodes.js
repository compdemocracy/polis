import { useEffect, useMemo, useRef, useState } from 'react'
import { Link, useParams } from 'react-router'

import { useConversationData } from '../../util/conversation_data'
import Pagination from './Pagination'
import PolisNet from '../../util/net'
import Spinner from '../framework/Spinner'

const COPY_FEEDBACK_MS = 2000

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
  const [copyResult, setCopyResult] = useState(null)

  // Filtering and pagination state
  const [waveFilter, setWaveFilter] = useState('')
  const [statusFilter, setStatusFilter] = useState('')
  const [limit] = useState(50)
  const [offset, setOffset] = useState(0)

  // Available waves for filter dropdown
  const [availableWaves, setAvailableWaves] = useState([])

  const waveSelectRef = useRef(null)
  const countRef = useRef(null)
  const focusCountAfterLoad = useRef(false)

  // Each request takes the next number; a response is used only while its
  // number is still the latest.
  const latestInvitesRequest = useRef(0)
  const latestWavesRequest = useRef(0)

  const loadInvites = async (newOffset = offset, resetOffset = false) => {
    if (!conversationId) return
    latestInvitesRequest.current += 1
    const request = latestInvitesRequest.current
    setLoading(true)
    setError(null)

    const actualOffset = resetOffset ? 0 : newOffset
    // Recorded before the request so that a retry asks for the page that failed
    setOffset(actualOffset)

    try {
      const params = {
        conversation_id: conversationId,
        limit,
        offset: actualOffset
      }

      if (waveFilter) params.wave_id = parseInt(waveFilter)
      if (statusFilter !== '') params.status = parseInt(statusFilter)

      const res = await PolisNet.polisGet('/api/v3/treevite/invites', params)
      if (request !== latestInvitesRequest.current) return

      setInvites(res?.invites || [])
      setPagination(res?.pagination || null)
    } catch (e) {
      if (request !== latestInvitesRequest.current) return
      setError(e?.responseText || e?.message || 'Failed to load invite codes')
    } finally {
      if (request === latestInvitesRequest.current) setLoading(false)
    }
  }

  const loadWaves = async () => {
    if (!conversationId) return
    latestWavesRequest.current += 1
    const request = latestWavesRequest.current
    try {
      const res = await PolisNet.polisGet('/api/v3/treevite/waves', {
        conversation_id: conversationId
      })
      if (request !== latestWavesRequest.current) return
      setAvailableWaves(Array.isArray(res) ? res : [])
    } catch {
      // Silently fail - waves are just for filtering
    }
  }

  // One effect covers the first load and every filter change. Its cleanup drops
  // any response still pending when the filters or conversation change, or on
  // unmount.
  useEffect(() => {
    if (!enabled) return undefined
    // Keep focus on the filter if it replaces a page change still in progress
    focusCountAfterLoad.current = false
    loadInvites(0, true)
    return () => {
      latestInvitesRequest.current += 1
    }
  }, [enabled, conversationId, waveFilter, statusFilter])

  useEffect(() => {
    if (!enabled) return undefined
    loadWaves()
    return () => {
      latestWavesRequest.current += 1
    }
  }, [enabled, conversationId])

  // The pagination and retry buttons unmount while loading, so keyboard focus
  // moves to the result count once the new page is shown.
  useEffect(() => {
    if (loading || !focusCountAfterLoad.current) return
    focusCountAfterLoad.current = false
    countRef.current?.focus()
  }, [loading])

  useEffect(() => {
    if (!copyResult) return undefined
    const timer = setTimeout(() => setCopyResult(null), COPY_FEEDBACK_MS)
    return () => clearTimeout(timer)
  }, [copyResult])

  const handlePageChange = (newOffset) => {
    focusCountAfterLoad.current = true
    loadInvites(newOffset)
  }

  const handleRetry = () => {
    focusCountAfterLoad.current = true
    loadInvites()
  }

  const handleClearFilters = () => {
    setWaveFilter('')
    setStatusFilter('')
    // The clear button is removed once no filter is active
    waveSelectRef.current?.focus()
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

  const handleCopy = async (event, invite) => {
    const row = event.currentTarget.closest('tr')
    let copied = true

    try {
      await navigator.clipboard.writeText(invite.invite_code)
    } catch {
      // The Clipboard API is missing on insecure origins and can be denied.
      // Select the code so it can still be copied by hand if this fails too.
      window.getSelection()?.selectAllChildren(row.querySelector('.codes-code'))
      copied = Boolean(document.execCommand?.('copy'))
    }

    setCopyResult({ id: invite.id, copied })
  }

  const getCopyText = (invite) => {
    if (copyResult?.id !== invite.id) return 'Copy'
    return copyResult.copied ? 'Copied' : 'Selected'
  }

  const getCopyMessage = () => {
    if (!copyResult) return ''
    return copyResult.copied ? 'Code copied' : 'Code selected, not copied'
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
      <header className="admin-title">
        <h1>Invite Codes</h1>
      </header>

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
            <Link className="admin-link" to={`/m/${conversationId}/invite-tree`}>
              Invite Tree
            </Link>
          </div>

          <div className="codes-tools">
            <div className="codes-filters" role="group" aria-labelledby="codes-filters-heading">
              <h2 id="codes-filters-heading" className="admin-sr-only">
                Filters
              </h2>
              <div className="codes-filter">
                <label htmlFor="codes-wave-filter">Wave</label>
                <select
                  id="codes-wave-filter"
                  className="admin-input"
                  ref={waveSelectRef}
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
                <label htmlFor="codes-status-filter">Status</label>
                <select
                  id="codes-status-filter"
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
                <button
                  type="button"
                  className="admin-link codes-clear"
                  onClick={handleClearFilters}>
                  Clear Filters
                </button>
              )}
            </div>

            <button
              type="button"
              className="admin-button"
              onClick={handleDownloadCsv}
              disabled={!conversationId || downloadLoading}>
              {downloadLoading ? 'Preparing…' : 'Download CSV'}
            </button>
          </div>

          <p className="admin-sr-only" role="status">
            {getCopyMessage()}
          </p>

          {loading ? (
            <Spinner />
          ) : error ? (
            <div className="codes-error">
              <p className="admin-error" role="alert">
                {String(error)}
              </p>
              <button type="button" className="admin-button" onClick={handleRetry}>
                Retry
              </button>
            </div>
          ) : invites.length > 0 ? (
            <>
              <p className="codes-count" ref={countRef} tabIndex={-1}>
                {pagination?.total
                  ? `Found ${pagination.total} invite code${pagination.total !== 1 ? 's' : ''}:`
                  : `Found ${invites.length} invite code${invites.length !== 1 ? 's' : ''}:`}
              </p>
              <table className="codes-table" aria-label="Invite codes">
                <thead>
                  <tr>
                    <th scope="col" className="codes-col-code">
                      Code
                    </th>
                    <th scope="col" className="codes-col-wave">
                      Wave
                    </th>
                    <th scope="col" className="codes-col-status">
                      Status
                    </th>
                    <th scope="col">Used At</th>
                    <th scope="col" className="codes-col-action">
                      <span className="admin-sr-only">Copy</span>
                    </th>
                  </tr>
                </thead>
                <tbody>
                  {invites.map((invite) => (
                    <tr
                      key={invite.id}
                      className={invite.status === 0 ? 'codes-unused' : undefined}>
                      <th scope="row">
                        <span className="codes-code">{invite.invite_code}</span>
                      </th>
                      <td className="codes-wave">
                        <span className="codes-label" aria-hidden="true">
                          Wave{' '}
                        </span>
                        {invite.wave || 'N/A'}
                      </td>
                      <td className="codes-status">{getStatusText(invite.status)}</td>
                      <td className="codes-used">
                        <span className="codes-label" aria-hidden="true">
                          Used at{' '}
                        </span>
                        {invite.invite_used_at
                          ? new Date(invite.invite_used_at).toLocaleString()
                          : '—'}
                      </td>
                      <td className="codes-action">
                        {invite.status === 0 && (
                          <button
                            type="button"
                            className="admin-button codes-copy"
                            aria-label={`Copy code ${invite.invite_code}`}
                            onClick={(e) => handleCopy(e, invite)}>
                            {getCopyText(invite)}
                          </button>
                        )}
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
            </>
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
