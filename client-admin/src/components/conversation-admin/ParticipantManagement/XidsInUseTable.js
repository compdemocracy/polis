import PropTypes from 'prop-types'
import { useState } from 'react'
import PolisNet from '../../../util/net'

const XidsInUseTable = ({ xids = [], conversationId }) => {
  const [downloadLoading, setDownloadLoading] = useState(false)

  const handleDownloadCsv = async () => {
    if (!conversationId) return
    try {
      setDownloadLoading(true)
      const token = await PolisNet.getAccessTokenSilentlySPA()

      const url = `/api/v3/xids/csv?conversation_id=${encodeURIComponent(conversationId)}`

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
      a.download = `xids_in_use_${conversationId}_${ts}.csv`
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

  return (
    <>
      <div className="people-actions">
        <button
          type="button"
          className="admin-button"
          onClick={handleDownloadCsv}
          disabled={downloadLoading || !conversationId}>
          {downloadLoading ? 'Preparing…' : 'Download CSV'}
        </button>
      </div>
      <table className="people-table" aria-label="XIDs in Use">
        <thead>
          <tr>
            <th scope="col" className="people-pid">
              PID
            </th>
            <th scope="col" className="people-xid">
              XID
            </th>
            <th scope="col" className="people-votes">
              Votes
            </th>
          </tr>
        </thead>
        <tbody>
          {xids.map((xidRecord, index) => (
            <tr key={`${xidRecord.pid}-${index}`}>
              <td className="people-pid">{xidRecord.pid}</td>
              <td className="people-xid">{xidRecord.xid}</td>
              <td className="people-votes">{xidRecord.vote_count ?? 0}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </>
  )
}

XidsInUseTable.propTypes = {
  xids: PropTypes.arrayOf(
    PropTypes.shape({
      pid: PropTypes.number.isRequired,
      xid: PropTypes.string.isRequired,
      vote_count: PropTypes.number
    })
  ),
  conversationId: PropTypes.string
}

export default XidsInUseTable
