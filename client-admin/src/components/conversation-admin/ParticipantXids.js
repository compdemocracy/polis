// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

import { Link } from 'theme-ui'
import { useState, useEffect } from 'react'
import PropTypes from 'prop-types'

import { useAuth } from 'react-oidc-context'
import PolisNet from '../../util/net'
import Url from '../../util/url'

const { urlPrefix } = Url

const getCurrentTimestamp = () => {
  const d = new Date()
  const pad = (n) => String(n).padStart(2, '0')
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}-${pad(d.getHours())}${pad(d.getMinutes())}`
}

const getDownloadFilename = (conversation_id) => {
  return `${getCurrentTimestamp()}-${conversation_id}-xid.csv`
}

const ParticipantXids = ({ conversation_id }) => {
  const { isLoading, isAuthenticated } = useAuth()

  const [state, setState] = useState({
    conversationUuid: null,
    isLoading: true,
    error: null
  })
  const [downloadError, setDownloadError] = useState(null)

  // The CSV route needs the admin's login: the file is fetched with the bearer
  // token and handed to the browser as a download, instead of being linked.
  const downloadXidCsv = async () => {
    const url = `${urlPrefix}api/v3/xid/${state.conversationUuid}-xid.csv`
    setDownloadError(null)
    try {
      const token = await PolisNet.getAccessTokenSilentlySPA()
      const response = await fetch(url, {
        headers: token ? { Authorization: `Bearer ${token}` } : {}
      })
      if (!response.ok) {
        throw new Error(`XID CSV download failed with status ${response.status}`)
      }
      const objectUrl = URL.createObjectURL(await response.blob())
      const anchor = document.createElement('a')
      anchor.href = objectUrl
      anchor.download = getDownloadFilename(conversation_id)
      document.body.appendChild(anchor)
      anchor.click()
      anchor.remove()
      URL.revokeObjectURL(objectUrl)
    } catch (error) {
      console.error('Error downloading XID CSV:', error)
      setDownloadError('Could not download the XID CSV')
    }
  }

  const loadConversationUuid = () => {
    // Use PolisNet.polisGet to ensure proper authorization header
    PolisNet.polisGet('/api/v3/conversationUuid', {
      conversation_id: conversation_id
    })
      .then((data) => {
        setState({
          conversationUuid: data.conversation_uuid,
          isLoading: false,
          error: null
        })
      })
      .catch((error) => {
        console.error('Error fetching UUID:', error)
        setState({
          conversationUuid: null,
          error: 'Failed to fetch conversation UUID',
          isLoading: false
        })
      })
  }

  const loadConversationUuidIfNeeded = () => {
    // Only load if we have a conversation ID and Auth is ready (not loading)
    if (conversation_id && !isLoading && !state.conversationUuid) {
      loadConversationUuid()
    }
  }

  useEffect(() => {
    // Try to load conversation UUID when component mounts
    loadConversationUuidIfNeeded()
  }, [])

  useEffect(() => {
    // Try again if conversation_id changes or auth state changes
    loadConversationUuidIfNeeded()
  }, [conversation_id, isLoading, isAuthenticated])

  const { conversationUuid, isLoading: uuidLoading, error } = state

  // Only calculate these values if we have a UUID
  const downloadFilename = getDownloadFilename(conversation_id)

  return (
    <div className="share-xids">
      <h3 className="share-xid-heading">External participant IDs</h3>
      <p className="share-text">
        If you supplied an external ID (XID) for each participant, use this file to match those IDs
        to the participant numbers in your export.
      </p>

      {uuidLoading ? (
        // Show loading indicator while fetching UUID
        <span className="share-status admin-muted">
          Loading conversation UUID for XID download...
        </span>
      ) : error ? (
        // Show error message if failed to fetch UUID
        <span className="share-status admin-error">
          Could not load conversation UUID for XID download
        </span>
      ) : conversationUuid ? (
        // Only show download links if we have the UUID
        <>
          <span className="share-download">
            <span className="share-filename admin-muted">{downloadFilename}</span>
            <button className="admin-button" type="button" onClick={downloadXidCsv}>
              Download CSV
            </button>
          </span>

          {downloadError ? <span className="share-status admin-error">{downloadError}</span> : null}

          <span className="share-command">
            {`curl -H "Authorization: Bearer <admin token>" ${urlPrefix}api/v3/xid/${conversationUuid}-xid.csv`}
          </span>
        </>
      ) : (
        // Fallback message when UUID is null but no error occurred
        <span className="share-status">No conversation UUID available for XID download</span>
      )}

      <h3 className="share-xid-heading share-xid-docs">What is an XID?</h3>

      <ul className="share-docs">
        <li>
          Sometimes, the{' '}
          <Link className="admin-link" target="_blank" href="https://compdemocracy.org/owner">
            owner
          </Link>{' '}
          of a{' '}
          <Link
            className="admin-link"
            target="_blank"
            href="https://compdemocracy.org/conversation">
            conversation
          </Link>{' '}
          has some existing linkage to the identity of their{' '}
          <Link className="admin-link" target="_blank" href="https://compdemocracy.org/participant">
            participants
          </Link>
          , i.e., they are sending out an email campaign or people are participating behind a login
          wall where the conversation is embedded
        </li>

        <li>
          A note: using{' '}
          <Link className="admin-link" target="_blank" href="https://compdemocracy.org/xid">
            xid
          </Link>{' '}
          assumes that the{' '}
          <Link className="admin-link" target="_blank" href="https://compdemocracy.org/owners">
            owner
          </Link>{' '}
          has the token, this is different from{' '}
          <Link
            className="admin-link"
            target="_blank"
            href="https://compdemocracy.org/creating-single-use-urls">
            creating single use urls
          </Link>
        </li>

        <li>
          <Link className="admin-link" target="_blank" href="https://compdemocracy.org/xid">
            xid
          </Link>{' '}
          works in the embedded case — i.e., the{' '}
          <Link className="admin-link" target="_blank" href="https://compdemocracy.org/owners">
            owner
          </Link>{' '}
          has added the{' '}
          <Link className="admin-link" target="_blank" href="https://compdemocracy.org/embed-code">
            embed code
          </Link>{' '}
          to a page on their own web property
        </li>

        <li>
          Once the{' '}
          <Link
            className="admin-link"
            target="_blank"
            href="https://compdemocracy.org/conversation">
            conversation
          </Link>{' '}
          has been embedded on a third party webpage, that page can, however it likes, via
          JavaScript or via templating for instance, add the data attribute{' '}
          <code>data-xid=&quot;test&quot;</code>
        </li>

        <li>
          The{' '}
          <Link className="admin-link" target="_blank" href="https://compdemocracy.org/xid">
            xid
          </Link>{' '}
          value for each participant will be available on the participation record in the{' '}
          <Link className="admin-link" target="_blank" href="https://compdemocracy.org/export">
            export
          </Link>
        </li>

        <li>
          <Link className="admin-link" target="_blank" href="https://compdemocracy.org/xid">
            Example
          </Link>
          <ul>
            <li>
              A common workflow for using{' '}
              <Link className="admin-link" target="_blank" href="https://compdemocracy.org/xid">
                xid
              </Link>{' '}
              involves a table of demographic data available from a polling provider
            </li>

            <li>
              <Link
                className="admin-link"
                target="_blank"
                href="https://compdemocracy.org/participant">
                Participants
              </Link>{' '}
              are sent an email and invited to participate
            </li>

            <li>
              Then, when the{' '}
              <Link
                className="admin-link"
                target="_blank"
                href="https://compdemocracy.org/participant">
                participant
              </Link>{' '}
              clicks through the email to a custom url, custom JavaScript written by whoever is
              controlling the third party website on which polis is embedded grabs a token out of
              the url and adds it to the
              <div className="share-inline">
                <code>data-xid=&quot;someTokenFromTheURLBarThatIdentifiesTheUser&quot;</code>
              </div>
            </li>
          </ul>
        </li>

        <li>Embed code parameter that allows login-less participation by known users</li>

        <li>
          Use a unique ID such as <code>data-xid=&quot;guid&quot;</code> or{' '}
          <code>data-xid=&quot;5647434556754623&quot;</code>. Avoid using an email address because
          it identifies the participant.
        </li>
      </ul>
    </div>
  )
}

ParticipantXids.propTypes = {
  conversation_id: PropTypes.string.isRequired
}

export default ParticipantXids
