import { useEffect, useMemo, useState } from 'react'
import { Link, useParams } from 'react-router'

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
  const baseUrl = `/m/${params.conversation_id}`

  const [waves, setWaves] = useState([])
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState(null)

  const [invitesPerUser, setInvitesPerUser] = useState('')
  const [ownerInvites, setOwnerInvites] = useState('')
  const [parentWaveOverride, setParentWaveOverride] = useState('') // empty string => default (latest)
  const [creating, setCreating] = useState(false)
  const [createdSummary, setCreatedSummary] = useState(null)

  const hasWaves = waves.length > 0
  const latestWave = waves.reduce((latest, row) => Math.max(latest, Number(row.wave)), 0)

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
    return [ipu, oi].every((n) => Number.isInteger(n) && n >= 0 && n <= 1000) && (ipu > 0 || oi > 0)
  }, [invitesPerUser, ownerInvites])

  const handleCreateWave = async () => {
    if (!conversationId || creating || !canCreate) return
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
      setInvitesPerUser('')
      setOwnerInvites('')
      await loadWaves()
    } catch (e) {
      setError(e?.responseText || e?.message || 'Failed to create wave')
    } finally {
      setCreating(false)
    }
  }

  return (
    <div className="admin-tree">
      <header className="admin-title">
        <h1>Invite Tree</h1>
      </header>

      {!enabled ? (
        <div className="tree-intro">
          <p className="tree-lead">
            Invite Tree is off. Turn it on in Configure to invite people in waves.
          </p>
          <Link className="admin-link" to={baseUrl}>
            Configure
          </Link>
        </div>
      ) : (
        <>
          <div className="tree-intro">
            <p className="tree-lead">
              This conversation is invite only. Participants must enter a valid invite code to vote
              or comment.
            </p>
            <Link className="admin-link" to={`${baseUrl}/invite-codes`}>
              Invite Codes
            </Link>
          </div>

          <details className="tree-help">
            <summary>How invites work</summary>
            <p>
              Each person in the parent wave gets the number of invites you set. Choose Root to
              start a new branch. Owner invites are additional codes for you to share directly.
            </p>
            <p>Capacity is the maximum size of a wave, including unused invites.</p>
          </details>

          <section className="tree-section" aria-labelledby="tree-waves-title">
            <h2 id="tree-waves-title">Waves</h2>
            {loading ? (
              <Spinner />
            ) : error ? (
              <p className="admin-error" role="alert">
                {String(error)}
              </p>
            ) : hasWaves ? (
              <table className="tree-waves" aria-labelledby="tree-waves-title">
                <thead>
                  <tr>
                    <th scope="col">Wave</th>
                    <th scope="col">Parent</th>
                    <th scope="col">Per person</th>
                    <th scope="col">Owner invites</th>
                    <th scope="col">Capacity</th>
                  </tr>
                </thead>
                <tbody>
                  {waves.map((w) => (
                    <tr key={w.id}>
                      <th scope="row">{w.wave}</th>
                      <td>{Number(w.parent_wave) || 'Root'}</td>
                      <td>{w.invites_per_user ?? 0}</td>
                      <td>{w.owner_invites ?? 0}</td>
                      <td>{w.size == null ? '—' : Number(w.size).toLocaleString('en-US')}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            ) : (
              <p className="admin-note">No waves yet. Create the initial wave below.</p>
            )}
          </section>

          <section className="tree-section" aria-labelledby="tree-create-title">
            <h2 id="tree-create-title">
              {loading || error ? 'Create a wave' : `Create wave ${latestWave + 1}`}
            </h2>

            <div className="tree-fields">
              <div className="tree-field tree-field-parent">
                <label htmlFor="tree-parent-wave">Parent wave</label>
                <select
                  className="admin-input"
                  id="tree-parent-wave"
                  disabled={creating}
                  value={parentWaveOverride}
                  onChange={(e) => setParentWaveOverride(e.target.value)}>
                  <option value="">
                    {hasWaves ? `Latest (wave ${latestWave})` : 'Latest (default)'}
                  </option>
                  <option value="0">Root (0)</option>
                  {waves.map((w) => (
                    <option key={w.id} value={w.wave}>{`Wave ${w.wave}`}</option>
                  ))}
                </select>
              </div>

              <div className="tree-field">
                <label htmlFor="tree-invites-per-user">Invites per person</label>
                <input
                  className="admin-input"
                  id="tree-invites-per-user"
                  type="number"
                  min={0}
                  max={1000}
                  disabled={creating}
                  aria-describedby="tree-limits"
                  value={invitesPerUser}
                  onChange={(e) => setInvitesPerUser(e.target.value)}
                />
              </div>

              <div className="tree-field">
                <label htmlFor="tree-owner-invites">Owner invites</label>
                <input
                  className="admin-input"
                  id="tree-owner-invites"
                  type="number"
                  min={0}
                  max={1000}
                  disabled={creating}
                  aria-describedby="tree-limits"
                  value={ownerInvites}
                  onChange={(e) => setOwnerInvites(e.target.value)}
                />
              </div>
            </div>

            <div className="tree-submit">
              <p id="tree-limits" className="admin-note">
                {canCreate || (invitesPerUser === '' && ownerInvites === '')
                  ? 'Enter invites per person, owner invites, or both.'
                  : 'Use whole numbers from 0 to 1,000, with at least one invite.'}
              </p>
              <button
                type="button"
                className="admin-button admin-primary"
                onClick={handleCreateWave}
                disabled={!canCreate || creating || loading}>
                {creating ? 'Creating…' : 'Create wave'}
              </button>
              {/* Stays mounted so that assistive technology announces the result. */}
              <div className="tree-feedback" role="status">
                {createdSummary ? (
                  <p>
                    Created wave {createdSummary.wave} with {createdSummary.invites_created}{' '}
                    {createdSummary.invites_created === 1 ? 'invite' : 'invites'}.
                  </p>
                ) : null}
              </div>
            </div>
          </section>
        </>
      )}
    </div>
  )
}

export default InviteTree
