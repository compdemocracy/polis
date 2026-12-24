// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

import { useEffect, useRef, useState } from 'react'
import PropTypes from 'prop-types'
import { Link, useParams } from 'react-router'

import { useConversationData } from '../../util/conversation_data'
import ConversationHasCommentsCheck from './ConversationHasCommentsCheck'
import ParticipantXids from './ParticipantXids'
import Url from '../../util/url'

const COPY_MESSAGES = {
  idle: '',
  copied: 'Copied',
  selected: 'Text selected. Use Copy.'
}

const CopyButton = ({ label, textRef, primary = false }) => {
  const [status, setStatus] = useState('idle')

  useEffect(() => {
    if (status !== 'copied') return undefined
    const timer = setTimeout(() => setStatus('idle'), 2000)
    return () => clearTimeout(timer)
  }, [status])

  const copy = async () => {
    const element = textRef.current
    if (!element) return
    try {
      await navigator.clipboard.writeText(element.textContent)
      setStatus('copied')
    } catch {
      // The clipboard is missing on insecure origins and can be refused:
      // select the text so it can be copied by hand.
      window.getSelection()?.selectAllChildren(element)
      setStatus('selected')
    }
  }

  return (
    <div className="share-copy">
      <button
        type="button"
        className={primary ? 'admin-button admin-primary' : 'admin-button'}
        onClick={copy}>
        {status === 'copied' ? COPY_MESSAGES.copied : label}
      </button>
      <span role="status" className={status === 'selected' ? 'admin-muted' : 'admin-sr-only'}>
        {COPY_MESSAGES[status]}
      </span>
    </div>
  )
}

CopyButton.propTypes = {
  label: PropTypes.string.isRequired,
  textRef: PropTypes.object.isRequired,
  primary: PropTypes.bool
}

const ShareAndEmbed = () => {
  const params = useParams()
  const conversationData = useConversationData()
  const linkRef = useRef(null)
  const embedRef = useRef(null)
  const participantUrl = conversationData.treevite_enabled
    ? Url.urlPrefix + 'alpha/' + params.conversation_id
    : Url.urlPrefix + params.conversation_id
  const embedCode =
    `<div class='polis' data-conversation_id='${params.conversation_id}'></div>\n` +
    `<script async src='${Url.urlPrefix}embed.js'></script>`

  const constructEmbeddedOnMarkup = () => {
    return (
      <p className="share-embedded" data-testid="embed-page">
        {'Embedded on: '}
        <a className="admin-link" target="blank" href={conversationData.parent_url}>
          {conversationData.parent_url}
        </a>
      </p>
    )
  }

  return (
    <div className="admin-share">
      <div className="admin-title">
        <h1>Distribute</h1>
      </div>

      <section className="share-link" aria-labelledby="share-link-heading">
        <h2 id="share-link-heading">Participant link</h2>
        <a className="share-url" ref={linkRef} target="blank" href={participantUrl}>
          {participantUrl}
        </a>
        <CopyButton label="Copy link" textRef={linkRef} primary />
      </section>

      <ConversationHasCommentsCheck
        conversation_id={params.conversation_id}
        strict_moderation={conversationData.strict_moderation}
      />

      <section className="share-group" aria-labelledby="share-embed-heading">
        <h2 id="share-embed-heading">Embed on your site</h2>
        <p className="share-text">
          This embed code can only be used to embed a single conversation.{' '}
          <Link className="admin-link" to="/integrate">
            I want to integrate pol.is on my entire site.
          </Link>
        </p>
        {conversationData.parent_url ? constructEmbeddedOnMarkup() : null}
        <div className="share-code">
          <pre>
            <code ref={embedRef}>{embedCode}</code>
          </pre>
          <CopyButton label="Copy code" textRef={embedRef} />
        </div>
      </section>

      <ParticipantXids key={params.conversation_id} conversation_id={params.conversation_id} />
    </div>
  )
}

export default ShareAndEmbed
