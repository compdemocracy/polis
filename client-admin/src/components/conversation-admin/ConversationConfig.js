// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

import { useCallback, useRef } from 'react'
import { useDispatch } from 'react-redux'
import emoji from '../../util/emoji'

import { CheckboxField } from './CheckboxField'
import { useConversationData } from '../../util/conversation_data'
import { POLIS2_YES, usePolis2Access } from '../../util/polis2Access'
import ModerateCommentsSeed from './ModerateCommentSeed'
import Spinner from '../framework/Spinner'
import {
  handleConversationDataUpdate,
  optimisticConversationDataUpdateOnTyping
} from '../../actions'

const ConversationConfig = () => {
  const dispatch = useDispatch()
  const conversationData = useConversationData()
  const { loading, error } = conversationData
  const polis2Access = usePolis2Access()
  const topicRef = useRef(null)
  const descriptionRef = useRef(null)

  const handleStringValueChange = useCallback(
    (field, value) => {
      let val = value
      if (field === 'help_bgcolor' || field === 'help_color') {
        if (!val.length) {
          val = 'default'
        }
      }
      dispatch(handleConversationDataUpdate(conversationData, field, val))
    },
    [dispatch, conversationData]
  )

  const handleConfigInputTyping = useCallback(
    (field, value) => {
      dispatch(optimisticConversationDataUpdateOnTyping(conversationData, field, value))
    },
    [dispatch, conversationData]
  )

  if (loading && !topicRef.current && !descriptionRef.current) {
    return <Spinner />
  }

  return (
    <div className="admin-config">
      <div className="admin-title">
        <h3 className="config-title">Configure</h3>
        <div className="config-status">
          {loading ? (
            <span className="admin-muted">{emoji('💾')} Saving</span>
          ) : (
            <span className="admin-muted">{emoji('⚡')} Up to date</span>
          )}
          {error ? <span className="admin-error">Error Saving</span> : null}
        </div>
      </div>

      <CheckboxField field="is_active" label="Conversation Is Open">
        Conversation is open. Unchecking disables both voting and commenting.
      </CheckboxField>

      <div className="config-field">
        <span className="config-label">Topic</span>
        <input
          ref={topicRef}
          className="admin-input config-topic"
          data-testid="topic"
          onBlur={(e) => handleStringValueChange('topic', e.target.value)}
          onChange={(e) => handleConfigInputTyping('topic', e.target.value)}
          value={conversationData.topic || ''}
        />
      </div>

      <div className="config-field">
        <span className="config-label">Description</span>
        <textarea
          ref={descriptionRef}
          className="admin-input config-description"
          data-testid="description"
          onBlur={(e) => handleStringValueChange('description', e.target.value)}
          onChange={(e) => handleConfigInputTyping('description', e.target.value)}
          value={conversationData.description || ''}
        />
      </div>

      <div className="config-group">
        <h6 className="config-heading">Seed Comments</h6>
        <div className="config-seeds">
          <ModerateCommentsSeed params={{ conversation_id: conversationData.conversation_id }} />
        </div>
      </div>

      <div className="config-group">
        <h6 className="config-heading">Customize the user interface</h6>

        <CheckboxField field="vis_type" label="Visualization" isIntegerBool>
          Participants can see the visualization
        </CheckboxField>

        <CheckboxField field="write_type" label="Comment form" isIntegerBool>
          Participants can submit comments
        </CheckboxField>

        <CheckboxField field="help_type" label="Help text" isIntegerBool>
          Show explanation text above voting and visualization
        </CheckboxField>

        <CheckboxField
          field="subscribe_type"
          label="Prompt participants to subscribe to updates"
          isIntegerBool>
          Prompt participants to subscribe to updates. A prompt is shown to users once they finish
          voting on all available comments. If enabled, participants may optionally provide their
          email address to receive notifications when there are new comments to vote on.
        </CheckboxField>

        <CheckboxField field="strict_moderation">
          No comments shown without moderator approval
        </CheckboxField>

        <CheckboxField field="treevite_enabled" label="Enable Invite Tree">
          [EXPERIMENTAL FEATURE] Enable Invite Tree. Nobody can participate without an invite.
          Invites are managed in waves.
        </CheckboxField>

        <span className="config-important">
          Participants always see the &quot;This comment is important&quot; checkbox; importance is
          always collected.
        </span>

        {polis2Access === POLIS2_YES && (
          <CheckboxField field="topics_enabled" label="Topics Enabled">
            [EXPERIMENTAL FEATURE] Participants can select priority topics. (Requires advanced
            reporting).
          </CheckboxField>
        )}
      </div>
    </div>
  )
}

export default ConversationConfig
