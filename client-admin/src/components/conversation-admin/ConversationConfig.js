// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

import { useRef } from 'react'
import { useDispatch } from 'react-redux'

import { CheckboxField } from './CheckboxField'
import { pendingChange, useConversationData } from '../../util/conversation_data'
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
  const { loading, drafts = {}, saveErrors } = conversationData
  const editing = Object.keys(drafts).length > 0
  const error = saveErrors
    ? Object.keys(saveErrors).some(
        (field) => field !== 'use_xid_whitelist' && field !== 'xid_required'
      )
    : conversationData.error
  const polis2Access = usePolis2Access()
  const topicRef = useRef(null)
  const descriptionRef = useRef(null)

  const handleStringValueChange = (field, value) => {
    // An earlier save can still be in flight, or this draft may have survived
    // navigating to another section and back without blurring the textarea.
    if (pendingChange(conversationData, field)?.value === value) return
    if (
      drafts[field] === undefined &&
      !saveErrors?.[field] &&
      value === (conversationData[field] || '')
    ) {
      return
    }
    dispatch(handleConversationDataUpdate(conversationData, field, value))
  }

  const handleConfigInputTyping = (field, value) => {
    dispatch(optimisticConversationDataUpdateOnTyping(conversationData, field, value))
  }

  // Only the first load replaces the form. Later loads are saves, and keep the fields in place.
  if (
    loading &&
    !conversationData.pending?.length &&
    !topicRef.current &&
    !descriptionRef.current
  ) {
    return (
      <div className="admin-config">
        <div className="admin-title">
          <h1>Configure</h1>
        </div>
        <Spinner />
      </div>
    )
  }

  return (
    <div className="admin-config">
      <div className="admin-title">
        <h1>Configure</h1>
        <div className="config-status">
          <span className="admin-muted" role="status">
            {loading ? 'Saving' : error ? null : editing ? 'Editing' : 'Up to date'}
          </span>
          {error ? (
            <span className="admin-error" role="alert">
              Error Saving
            </span>
          ) : null}
        </div>
      </div>

      <CheckboxField field="is_active" label="Open for participation">
        Closing stops both voting and commenting.
      </CheckboxField>

      <div className="config-field">
        <label className="config-label" htmlFor="config-topic">
          Topic
        </label>
        <textarea
          ref={topicRef}
          id="config-topic"
          className="admin-input config-topic"
          rows={2}
          dir="auto"
          data-testid="topic"
          aria-invalid={Boolean(saveErrors?.topic)}
          aria-describedby={saveErrors?.topic ? 'config-topic-error' : undefined}
          onBlur={(e) => handleStringValueChange('topic', e.target.value)}
          onKeyDown={(e) => {
            // Allow a long title to wrap, while keeping the topic a single line.
            if (e.key === 'Enter' && !e.nativeEvent.isComposing) e.preventDefault()
          }}
          onChange={(e) =>
            handleConfigInputTyping('topic', e.target.value.replace(/[\r\n]+/g, ' '))
          }
          value={conversationData.topic || ''}
        />
        {saveErrors?.topic && (
          <button
            id="config-topic-error"
            type="button"
            className="admin-link"
            onClick={() => handleStringValueChange('topic', conversationData.topic || '')}>
            Retry saving topic
          </button>
        )}
      </div>

      <div className="config-field">
        <label className="config-label" htmlFor="config-description">
          Description
        </label>
        <textarea
          ref={descriptionRef}
          id="config-description"
          className="admin-input config-description"
          rows={4}
          dir="auto"
          data-testid="description"
          aria-invalid={Boolean(saveErrors?.description)}
          aria-describedby={saveErrors?.description ? 'config-description-error' : undefined}
          onBlur={(e) => handleStringValueChange('description', e.target.value)}
          onChange={(e) => handleConfigInputTyping('description', e.target.value)}
          value={conversationData.description || ''}
        />
        {saveErrors?.description && (
          <button
            id="config-description-error"
            type="button"
            className="admin-link"
            onClick={() =>
              handleStringValueChange('description', conversationData.description || '')
            }>
            Retry saving description
          </button>
        )}
      </div>

      <section className="config-group">
        <h2 className="config-heading">Seed Comments</h2>
        <div className="config-seeds">
          <ModerateCommentsSeed params={{ conversation_id: conversationData.conversation_id }} />
        </div>
      </section>

      <section className="config-group">
        <h2 className="config-heading">Customize the user interface</h2>

        <CheckboxField field="vis_type" label="Visualization" isIntegerBool>
          Participants can see the visualization
        </CheckboxField>

        <CheckboxField field="write_type" label="Comment form" isIntegerBool>
          Participants can submit comments
        </CheckboxField>

        <p className="config-important">
          Participants always see the &quot;This comment is important&quot; checkbox; importance is
          always collected.
        </p>

        <CheckboxField field="help_type" label="Help text" isIntegerBool>
          Show explanation text above voting and visualization
        </CheckboxField>

        {polis2Access === POLIS2_YES && (
          <CheckboxField field="topics_enabled" label="Topics Enabled">
            [EXPERIMENTAL FEATURE] Participants can select priority topics. (Requires advanced
            reporting).
          </CheckboxField>
        )}

        <CheckboxField
          field="subscribe_type"
          label="Prompt participants to subscribe to updates"
          isIntegerBool>
          Prompt participants to subscribe to updates. A prompt is shown to users once they finish
          voting on all available comments. If enabled, participants may optionally provide their
          email address to receive notifications when there are new comments to vote on.
        </CheckboxField>
      </section>

      <section className="config-group">
        <h2 className="config-heading">Moderation and invitations</h2>

        <CheckboxField field="strict_moderation" label="Strict moderation">
          No comments shown without moderator approval
        </CheckboxField>

        <CheckboxField field="treevite_enabled" label="Enable Invite Tree">
          [EXPERIMENTAL FEATURE] Enable Invite Tree. Nobody can participate without an invite.
          Invites are managed in waves.
        </CheckboxField>
      </section>
    </div>
  )
}

export default ConversationConfig
