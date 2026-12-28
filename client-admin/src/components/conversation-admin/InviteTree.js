import { useEffect, useMemo, useState } from 'react'
import { useParams } from 'react-router'

import { useConversationData } from '../../util/conversation_data'
import PolisNet from '../../util/net'
import Spinner from '../framework/Spinner'

const InviteTree = () => {
  const params = useParams()
  const conversationData = useConversationData()
  const enabled = Boolean(conversationData?.treevite_enabled)
  const conversationId = useMemo(
    () => conversationData?.conversation_id || params.conversation_id,
    [conversationData?.conversation_id, params.conversation_id]
  )

  const [waves, setWaves] = useState([])
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState(null)

  const [invitesPerUser, setInvitesPerUser] = useState('')
  const [ownerInvites, setOwnerInvites] = useState('')
  const [parentWaveOverride, setParentWaveOverride] = useState('') // empty string => default (latest)
  const [creating, setCreating] = useState(false)
  const [createdSummary, setCreatedSummary] = useState(null)

  const hasWaves = waves && waves.length > 0

  const loadWaves = async () => {
    if (!conversationId) return
    setLoading(true)
    setError(null)
    try {
      const res = await PolisNet.polisGet('/api/v3/treevite/waves', {
        conversation_id: conversationId
      })
      setWaves(Array.isArray(res) ? res : [])
    } catch (e) {
      setError(e?.responseText || e?.message || 'Failed to load waves')
    } finally {
      setLoading(false)
    }
  }

  useEffect(() => {
    if (enabled) {
      loadWaves()
    }
  }, [enabled, conversationId])

  const canCreate = useMemo(() => {
    const ipu = Number(invitesPerUser || 0)
    const oi = Number(ownerInvites || 0)
    return ipu > 0 || oi > 0
  }, [invitesPerUser, ownerInvites])

  const handleCreateWave = async () => {
    if (!conversationId || !canCreate) return
    setCreating(true)
    setError(null)
    setCreatedSummary(null)
    try {
      const body = {
        conversation_id: conversationId
      }
      if (invitesPerUser !== '') body.invites_per_user = Number(invitesPerUser)
      if (ownerInvites !== '') body.owner_invites = Number(ownerInvites)
      if (parentWaveOverride !== '') body.parent_wave = Number(parentWaveOverride)

      const res = await PolisNet.polisPost('/api/v3/treevite/waves', body)
      setCreatedSummary({ wave: res?.wave, invites_created: res?.invites_created })
      // Refresh list and clear only the owner/ipu fields (keep parent selector as-is)
      await loadWaves()
    } catch (e) {
      setError(e?.responseText || e?.message || 'Failed to create wave')
    } finally {
      setCreating(false)
    }
  }

  return (
    <div className="admin-tree">
      <div className="admin-title">
        <h3>Invite Tree</h3>
      </div>

      {!enabled ? (
        <p className="tree-lead tree-off">
          Invite Tree is off. Turn it on in Configure to invite people in waves.
        </p>
      ) : (
        <>
          <p className="tree-lead">
            This conversation is invite only. Participants must enter a valid invite code to vote or
            comment.
          </p>

          <div className="tree-section">
            <h6>Waves</h6>
            {loading ? (
              <Spinner />
            ) : error ? (
              <p className="admin-error">{String(error)}</p>
            ) : hasWaves ? (
              <table className="tree-waves">
                <thead>
                  <tr>
                    <th>Wave</th>
                    <th>Parent</th>
                    <th>Per person</th>
                    <th>Owner invites</th>
                    <th>Capacity</th>
                  </tr>
                </thead>
                <tbody>
                  {waves.map((w) => (
                    <tr key={w.id}>
                      <td>{w.wave}</td>
                      <td>{w.parent_wave || 0}</td>
                      <td>{w.invites_per_user || 0}</td>
                      <td>{w.owner_invites || 0}</td>
                      <td>{w.size || 0}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            ) : (
              <p className="admin-note">No waves yet. Create the initial wave below.</p>
            )}
          </div>

          <div className="tree-section">
            <h6>Create Next Wave</h6>

            <div className="tree-fields">
              <div className="tree-field">
                <span className="tree-caption">Invites per person</span>
                <input
                  className="admin-input"
                  type="number"
                  min={0}
                  max={1000}
                  value={invitesPerUser}
                  onChange={(e) => setInvitesPerUser(e.target.value)}
                />
              </div>

              <div className="tree-field">
                <span className="tree-caption">Owner invites</span>
                <input
                  className="admin-input"
                  type="number"
                  min={0}
                  max={1000}
                  value={ownerInvites}
                  onChange={(e) => setOwnerInvites(e.target.value)}
                />
              </div>

              <div className="tree-field tree-field-parent">
                <span className="tree-caption">Parent wave</span>
                <select
                  className="admin-input"
                  value={parentWaveOverride}
                  onChange={(e) => setParentWaveOverride(e.target.value)}>
                  <option value="">Latest (default)</option>
                  <option value="0">Root (0)</option>
                  {waves.map((w) => (
                    <option key={w.id} value={w.wave}>{`Wave ${w.wave}`}</option>
                  ))}
                </select>
              </div>
            </div>

            <div className="tree-submit">
              <button
                className="admin-button admin-primary"
                onClick={handleCreateWave}
                disabled={!canCreate || creating}>
                {creating ? 'Creating…' : 'Create wave'}
              </button>
            </div>

            {createdSummary ? (
              <p className="tree-feedback">
                Created wave {createdSummary.wave} with {createdSummary.invites_created}{' '}
                {createdSummary.invites_created === 1 ? 'invite' : 'invites'}.
              </p>
            ) : null}
          </div>
        </>
      )}
    </div>
  )
}

export default InviteTree
