import { useEffect, useState } from 'react'
import PropTypes from 'prop-types'
import PolisNet from '../../../util/net'
import Spinner from '../../framework/Spinner'
import Pagination from '../Pagination'
import UploadXidsModal from './UploadXidsModal'

const XidAllowListTable = ({ conversationId }) => {
  const [xids, setXids] = useState([])
  const [pagination, setPagination] = useState(null)
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState(null)
  const [limit] = useState(50)
  const [downloadLoading, setDownloadLoading] = useState(false)
  const [isUploadModalOpen, setIsUploadModalOpen] = useState(false)

  const loadXidAllowList = async (newOffset = 0) => {
    if (!conversationId) return
    setLoading(true)
    setError(null)

    try {
      const res = await PolisNet.polisGet('/api/v3/xidAllowList', {
        conversation_id: conversationId,
        limit,
        offset: newOffset
      })

      setXids(res?.xids || [])
      setPagination(res?.pagination || null)
    } catch (e) {
      setError(e?.responseText || e?.message || 'Failed to load XID Allow List')
    } finally {
      setLoading(false)
    }
  }

  useEffect(() => {
    if (conversationId) {
      loadXidAllowList(0)
    }
  }, [conversationId])

  const handlePageChange = (newOffset) => {
    loadXidAllowList(newOffset)
  }

  const handleDownloadCsv = async () => {
    if (!conversationId) return
    try {
      setDownloadLoading(true)
      const token = await PolisNet.getAccessTokenSilentlySPA()

      const url = `/api/v3/xidAllowList/csv?conversation_id=${encodeURIComponent(conversationId)}`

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
      a.download = `xid_allow_list_${conversationId}_${ts}.csv`
      document.body.appendChild(a)
      a.click()
      a.remove()
      window.URL.revokeObjectURL(blobUrl)
    } catch (e) {
      alert(e?.message || 'Failed to download CSV')
    } finally {
      setDownloadLoading(false)
    }
  }

  const handleUploadXids = async (xidsList, replaceAll = false) => {
    if (!conversationId || !xidsList || xidsList.length === 0) {
      return
    }

    try {
      setLoading(true)
      await PolisNet.polisPost('/api/v3/xidAllowList', {
        xid_allow_list: xidsList,
        conversation_id: conversationId,
        replace_all: replaceAll
      })

      // Close modal and reload list after successful upload
      setIsUploadModalOpen(false)
      await loadXidAllowList(0) // Reload after upload
    } catch (e) {
      alert(e?.responseText || e?.message || 'Failed to upload XIDs')
    } finally {
      setLoading(false)
    }
  }

  if (loading && !xids.length) {
    return <Spinner />
  }

  if (error) {
    return <p className="admin-error people-message">{error}</p>
  }

  if (xids.length === 0) {
    return (
      <>
        <div className="people-actions">
          <button
            className="admin-button admin-primary"
            onClick={() => setIsUploadModalOpen(true)}
            disabled={!conversationId}>
            Upload XIDs
          </button>
          <button
            className="admin-button"
            onClick={handleDownloadCsv}
            disabled={downloadLoading || !conversationId}>
            {downloadLoading ? 'Preparing…' : 'Download CSV'}
          </button>
        </div>
        <UploadXidsModal
          isOpen={isUploadModalOpen}
          onClose={() => setIsUploadModalOpen(false)}
          onUpload={handleUploadXids}
          conversationId={conversationId}
        />
        <p className="people-empty">No XIDs in the allow list for this conversation.</p>
      </>
    )
  }

  return (
    <>
      <div className="people-actions">
        <button
          className="admin-button admin-primary"
          onClick={() => setIsUploadModalOpen(true)}
          disabled={!conversationId}>
          Upload XIDs
        </button>
        <button
          className="admin-button"
          onClick={handleDownloadCsv}
          disabled={downloadLoading || !conversationId}>
          {downloadLoading ? 'Preparing…' : 'Download CSV'}
        </button>
      </div>
      <UploadXidsModal
        isOpen={isUploadModalOpen}
        onClose={() => setIsUploadModalOpen(false)}
        onUpload={handleUploadXids}
        conversationId={conversationId}
      />
      <table className="people-table" aria-label="XIDs Allowed">
        <thead>
          <tr>
            <th className="people-pid">PID</th>
            <th className="people-xid">XID</th>
          </tr>
        </thead>
        <tbody>
          {xids.map((xidRecord, index) => (
            <tr key={`${xidRecord.xid}-${index}`}>
              <td className={xidRecord.pid ? 'people-pid' : 'people-pid people-pid-none'}>
                {xidRecord.pid ?? '—'}
              </td>
              <td className="people-xid">{xidRecord.xid}</td>
            </tr>
          ))}
        </tbody>
      </table>
      <Pagination pagination={pagination} onPageChange={handlePageChange} loading={loading} />
    </>
  )
}

XidAllowListTable.propTypes = {
  conversationId: PropTypes.string
}

// Expected xids format: [{pid: number | null, xid: string}, ...]

export default XidAllowListTable
