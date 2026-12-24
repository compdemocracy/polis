// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

import { useState, useEffect, useRef } from 'react'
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

const DocsLink = ({ href, children }) => (
  <a className="admin-link" target="_blank" rel="noreferrer" href={href}>
    {children}
  </a>
)

DocsLink.propTypes = {
  href: PropTypes.string.isRequired,
  children: PropTypes.node.isRequired
}

const COPY_MESSAGES = {
  idle: '',
  copied: 'Copied',
  selected: 'Text selected. Use Copy.'
}

const CopyableCommand = ({ command }) => {
  const commandRef = useRef(null)
  const [status, setStatus] = useState('idle')

  useEffect(() => {
    if (status !== 'copied') return undefined
    const timer = setTimeout(() => setStatus('idle'), 2000)
    return () => clearTimeout(timer)
  }, [status])

  const copy = async () => {
    try {
      await navigator.clipboard.writeText(command)
      setStatus('copied')
    } catch {
      // The clipboard is missing on insecure origins and can be refused:
      // select the text so it can be copied by hand.
      if (commandRef.current) {
        window.getSelection()?.selectAllChildren(commandRef.current)
        setStatus('selected')
      }
    }
  }

  return (
    <div className="share-code">
      <pre>
        <code ref={commandRef}>{command}</code>
      </pre>
      <div className="share-copy">
        <button type="button" className="admin-button" onClick={copy}>
          {status === 'copied' ? COPY_MESSAGES.copied : 'Copy command'}
        </button>
        <span role="status" className={status === 'selected' ? 'admin-muted' : 'admin-sr-only'}>
          {COPY_MESSAGES[status]}
        </span>
      </div>
    </div>
  )
}

CopyableCommand.propTypes = {
  command: PropTypes.string.isRequired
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

  const [attempt, setAttempt] = useState(0)

  useEffect(() => {
    if (!conversation_id || isLoading || !isAuthenticated) return undefined
    let current = true
    setState({ conversationUuid: null, isLoading: true, error: null })
    PolisNet.polisGet('/api/v3/conversationUuid', { conversation_id })
      .then((data) => {
        if (current) {
          setState({ conversationUuid: data.conversation_uuid, isLoading: false, error: null })
        }
      })
      .catch((error) => {
        if (current) {
          console.error('Error fetching UUID:', error)
          setState({ conversationUuid: null, isLoading: false, error: true })
        }
      })
    return () => {
      current = false
    }
  }, [conversation_id, isLoading, isAuthenticated, attempt])

  const { conversationUuid, isLoading: uuidLoading, error } = state

  // Only calculate these values if we have a UUID
  const downloadFilename = getDownloadFilename(conversation_id)

  return (
    <section className="share-group" aria-labelledby="share-xid-heading">
      <h2 id="share-xid-heading">External participant IDs</h2>
      <p className="share-text">
        If you supplied an external ID (XID) for each participant, use this file to match those IDs
        to the participant numbers in your export.
      </p>

      {uuidLoading ? (
        // Show loading indicator while fetching UUID
        <p className="admin-muted" role="status">
          Loading conversation UUID for XID download...
        </p>
      ) : error ? (
        // Show error message if failed to fetch UUID
        <p className="admin-error" role="alert">
          <span>Could not load conversation UUID for XID download</span>{' '}
          <button type="button" className="admin-link" onClick={() => setAttempt((n) => n + 1)}>
            Retry
          </button>
        </p>
      ) : conversationUuid ? (
        // Only show the download if we have the UUID
        <>
          <div className="share-download">
            <span className="admin-muted" id="xid-filename">
              {downloadFilename}
            </span>
            <button
              type="button"
              className="admin-button"
              onClick={downloadXidCsv}
              aria-describedby="xid-filename">
              Download CSV
            </button>
          </div>

          {downloadError ? (
            <p className="admin-error share-download-error" role="alert">
              {downloadError}
            </p>
          ) : null}
        </>
      ) : (
        // Fallback message when UUID is null but no error occurred
        <p className="admin-muted">No conversation UUID available for XID download</p>
      )}

      <div className="share-folds">
        {conversationUuid && !uuidLoading && !error ? (
          <details className="share-fold">
            <summary>Command line</summary>
            <CopyableCommand
              command={`curl -H "Authorization: Bearer <admin token>" ${urlPrefix}api/v3/xid/${conversationUuid}-xid.csv`}
            />
          </details>
        ) : null}

        <details className="share-fold">
          <summary>
            <h3>What is an XID?</h3>
          </summary>
          <ul>
            <li>
              Sometimes, the <DocsLink href="https://compdemocracy.org/owner">owner</DocsLink> of a{' '}
              <DocsLink href="https://compdemocracy.org/conversation">conversation</DocsLink> has
              some existing linkage to the identity of their{' '}
              <DocsLink href="https://compdemocracy.org/participant">participants</DocsLink>, i.e.,
              they are sending out an email campaign or people are participating behind a login wall
              where the conversation is embedded
            </li>

            <li>
              A note: using <DocsLink href="https://compdemocracy.org/xid">xid</DocsLink> assumes
              that the <DocsLink href="https://compdemocracy.org/owners">owner</DocsLink> has the
              token, this is different from{' '}
              <DocsLink href="https://compdemocracy.org/creating-single-use-urls">
                creating single use urls
              </DocsLink>
            </li>

            <li>
              <DocsLink href="https://compdemocracy.org/xid">xid</DocsLink> works in the embedded
              case — i.e., the <DocsLink href="https://compdemocracy.org/owners">owner</DocsLink>{' '}
              has added the{' '}
              <DocsLink href="https://compdemocracy.org/embed-code">embed code</DocsLink> to a page
              on their own web property
            </li>

            <li>
              Once the{' '}
              <DocsLink href="https://compdemocracy.org/conversation">conversation</DocsLink> has
              been embedded on a third party webpage, that page can, however it likes, via
              JavaScript or via templating for instance, add the data attribute{' '}
              <code>data-xid=&quot;test&quot;</code>
            </li>

            <li>
              The <DocsLink href="https://compdemocracy.org/xid">xid</DocsLink> value for each
              participant will be available on the participation record in the{' '}
              <DocsLink href="https://compdemocracy.org/export">export</DocsLink>
            </li>

            <li>
              <DocsLink href="https://compdemocracy.org/xid">Example</DocsLink>
              <ul>
                <li>
                  A common workflow for using{' '}
                  <DocsLink href="https://compdemocracy.org/xid">xid</DocsLink> involves a table of
                  demographic data available from a polling provider
                </li>

                <li>
                  <DocsLink href="https://compdemocracy.org/participant">Participants</DocsLink> are
                  sent an email and invited to participate
                </li>

                <li>
                  Then, when the{' '}
                  <DocsLink href="https://compdemocracy.org/participant">participant</DocsLink>{' '}
                  clicks through the email to a custom url, custom JavaScript written by whoever is
                  controlling the third party website on which polis is embedded grabs a token out
                  of the url and adds it to the{' '}
                  <code>data-xid=&quot;someTokenFromTheURLBarThatIdentifiesTheUser&quot;</code>
                </li>
              </ul>
            </li>

            <li>Embed code parameter that allows login-less participation by known users</li>

            <li>
              Use a unique ID such as <code>data-xid=&quot;guid&quot;</code> or{' '}
              <code>data-xid=&quot;5647434556754623&quot;</code>. Avoid using an email address
              because it identifies the participant.
            </li>
          </ul>
        </details>
      </div>
    </section>
  )
}

ParticipantXids.propTypes = {
  conversation_id: PropTypes.string.isRequired
}

export default ParticipantXids
