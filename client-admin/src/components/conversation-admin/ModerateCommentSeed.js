// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

import { Link } from 'theme-ui'
import { useSelector, useDispatch } from 'react-redux'
import { useState, useRef } from 'react'
import PropTypes from 'prop-types'

import strings from '../../strings/strings'
import {
  handleBulkSeedCommentSubmit,
  handleSeedCommentSubmit,
  seedCommentChanged
} from '../../actions'

const ModerateCommentsSeed = ({ params }) => {
  const dispatch = useDispatch()
  const { seedText, loading, success, error } = useSelector((state) => state.seed_comments)

  const [csvText, setCsvText] = useState(undefined)
  const seedFormRef = useRef(null)

  const handleSubmitSeed = () => {
    const comment = {
      txt: seedFormRef.current.value,
      conversation_id: params.conversation_id,
      is_seed: true
    }
    dispatch(handleSeedCommentSubmit(comment))
  }

  const handleSubmitSeedBulk = () => {
    dispatch(
      handleBulkSeedCommentSubmit(
        {
          csv: csvText,
          conversation_id: params.conversation_id,
          is_seed: true
        },
        params.setOnComplete
      )
    )
  }

  const handleFileChange = (e) => {
    const file = e.target.files[0]
    if (!file) {
      return
    }

    const reader = new FileReader()
    reader.onload = (event) => {
      const text = event.target.result
      setCsvText(text)
    }
    reader.readAsText(file)
  }

  const handleTextareaChange = (e) => {
    dispatch(seedCommentChanged(e.target.value))
  }

  const getButtonText = () => {
    let text = 'Submit'

    if (success) {
      text = 'Success!'
    }

    if (loading) {
      text = 'Saving...'
    }

    return text
  }

  return (
    <div className="admin-seed">
      {params.uploadOnly ? null : (
        <>
          <span className="seed-intro">
            Add{' '}
            <Link
              className="admin-link"
              target="_blank"
              href="https://compdemocracy.org/seed-comments">
              seed comments or bulk upload as csv
            </Link>{' '}
            for participants to vote on:
          </span>
          <div className="seed-field">
            <textarea
              className="admin-input seed-textarea"
              onChange={handleTextareaChange}
              maxLength="400"
              data-testid="seed_form"
              value={seedText}
              ref={seedFormRef}
            />
          </div>
          <div className="seed-actions">
            <button className="admin-button admin-primary" onClick={handleSubmitSeed}>
              {getButtonText()}
            </button>
            {error ? <span className="admin-error seed-error">{strings(error)}</span> : null}
          </div>
        </>
      )}
      <div className="seed-csv">
        <h6 className="seed-label">Upload a CSV of seed comments</h6>
        {params.uploadOnly ? (
          <>
            <span className="seed-format">CSV format</span>
            <pre className="seed-example">
              <code>
                comment_text,original_id
                <br />
                This is sample comment one,550e8400-e29b-41d4-a716-446655440000
                <br />
                This is sample comment two,550e8400-e29b-41d4-a716-446655440000
              </code>
            </pre>
            <span className="seed-format-note">original_id MUST be a UUID.</span>
          </>
        ) : (
          <>
            <span className="seed-format">CSV format</span>
            <pre className="seed-example">
              <code>
                comment_text
                <br />
                This is sample comment one
                <br />
                This is sample comment two
              </code>
            </pre>
          </>
        )}
        <div className="seed-actions">
          <input
            className="seed-file"
            onChange={handleFileChange}
            type="file"
            id="csvFile"
            accept=".csv"></input>
          <button
            className="admin-button admin-primary"
            disabled={loading || !csvText}
            onClick={handleSubmitSeedBulk}
            data-testid="upload-csv-button">
            {getButtonText()}
          </button>
          {error ? <span className="admin-error seed-error">{strings(error)}</span> : null}
        </div>
      </div>
    </div>
  )
}

ModerateCommentsSeed.propTypes = {
  params: PropTypes.shape({
    conversation_id: PropTypes.string.isRequired,
    uploadOnly: PropTypes.bool,
    setOnComplete: PropTypes.func
  }).isRequired
}

export default ModerateCommentsSeed
