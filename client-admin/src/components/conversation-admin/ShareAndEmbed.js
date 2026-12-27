// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

import { Link, useParams } from 'react-router'

import { useConversationData } from '../../util/conversation_data'
import ConversationHasCommentsCheck from './ConversationHasCommentsCheck'
import ParticipantXids from './ParticipantXids'
import Url from '../../util/url'

const ShareAndEmbed = () => {
  const params = useParams()
  const conversationData = useConversationData()
  const participantUrl = conversationData.treevite_enabled
    ? Url.urlPrefix + 'alpha/' + params.conversation_id
    : Url.urlPrefix + params.conversation_id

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
        <h3 className="share-title">Distribute</h3>
      </div>
      <ConversationHasCommentsCheck
        conversation_id={params.conversation_id}
        strict_moderation={conversationData.strict_moderation}
      />
      <div className="share-link">
        <span className="share-label">Participant link</span>
        <span className="share-url-line">
          <a className="share-url" target="blank" href={participantUrl}>
            {participantUrl}
          </a>
        </span>
      </div>
      <div className="share-group">
        <span className="share-label share-heading">Embed on your site</span>
        <div className="share-code">
          <pre>
            {'<div'}
            {" class='polis'"}
            {" data-conversation_id='" + params.conversation_id + "'>"}
            {'</div>\n'}
            {"<script async src='" + Url.urlPrefix + "embed.js'></script>"}
          </pre>
        </div>
        <span className="share-text">
          This embed code can only be used to embed a single conversation.{' '}
          <Link className="admin-link" to="/integrate">
            I want to integrate pol.is on my entire site.
          </Link>
        </span>
        <div>{conversationData.parent_url ? constructEmbeddedOnMarkup() : ''}</div>
      </div>

      <ParticipantXids conversation_id={params.conversation_id} />
    </div>
  )
}

export default ShareAndEmbed
