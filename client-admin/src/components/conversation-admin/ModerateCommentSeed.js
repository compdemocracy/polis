// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

import { useSelector, useDispatch } from 'react-redux'
import { useId, useRef } from 'react'
import { useCsvFile } from './useCsvFile'
import PropTypes from 'prop-types'

import strings from '../../strings/strings'
import {
  handleBulkSeedCommentSubmit,
  handleSeedCommentSubmit,
  seedCommentChanged
} from '../../actions'

const unsentSeed = { seedText: '', loading: false, success: false, error: false }

const ModerateCommentsSeed = ({ params }) => {
  const dispatch = useDispatch()
  const seed = useSelector((state) => state.seed_comments)
  // Text typed and submissions made in another conversation are not shown here.
  const { seedText, loading, success, error } =
    seed.conversation_id === params.conversation_id ? seed : unsentSeed

  const { csvText, selectFile, fileError } = useCsvFile()
  const seedFormRef = useRef(null)
  const id = useId()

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

  const handleTextareaChange = (e) => {
    dispatch(seedCommentChanged(e.target.value, params.conversation_id))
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
        <div className="seed-single">
          <p className="admin-muted">
            Add{' '}
            <a
              className="admin-link"
              target="_blank"
              rel="noreferrer"
              href="https://compdemocracy.org/seed-comments">
              seed comments or bulk upload as csv
            </a>{' '}
            for participants to vote on:
          </p>
          <label className="seed-label" htmlFor={`${id}-text`}>
            Seed comment
          </label>
          <textarea
            id={`${id}-text`}
            className="admin-input seed-textarea"
            aria-describedby={`${id}-count`}
            dir="auto"
            disabled={loading}
            onChange={handleTextareaChange}
            maxLength="400"
            data-testid="seed_form"
            value={seedText}
            ref={seedFormRef}
          />
          <div className="seed-actions">
            <button
              type="button"
              className="admin-button admin-primary"
              disabled={loading || !seedText?.trim()}
              onClick={handleSubmitSeed}>
              {getButtonText()}
            </button>
            <span id={`${id}-count`} className="seed-count">
              {seedText?.length ?? 0} / 400
            </span>
            {error ? (
              <p className="admin-error seed-error" role="alert">
                {strings(error)}
              </p>
            ) : null}
          </div>
        </div>
      )}
      <div className="seed-csv">
        <h3 id={`${id}-csv`} className="seed-label">
          Upload a CSV of seed comments
        </h3>
        <details className="import-format">
          <summary>CSV format</summary>
          {params.uploadOnly ? (
            <>
              <pre className="seed-example">
                <code>
                  comment_text,original_id
                  <br />
                  This is sample comment one,550e8400-e29b-41d4-a716-446655440000
                  <br />
                  This is sample comment two,550e8400-e29b-41d4-a716-446655440001
                </code>
              </pre>
              <p className="admin-note">Each original_id must be a unique UUID.</p>
            </>
          ) : (
            <pre className="seed-example">
              <code>
                comment_text
                <br />
                This is sample comment one
                <br />
                This is sample comment two
              </code>
            </pre>
          )}
        </details>
        <div className="seed-actions">
          <input
            className="seed-file"
            aria-labelledby={`${id}-csv`}
            disabled={loading}
            onChange={selectFile}
            type="file"
            id="csvFile"
            accept=".csv"
          />
          <button
            type="button"
            className="admin-button admin-primary"
            disabled={loading || !csvText}
            onClick={handleSubmitSeedBulk}
            data-testid="upload-csv-button">
            {getButtonText()}
          </button>
          {fileError && (
            <p className="admin-error seed-error" role="alert">
              {fileError}
            </p>
          )}
          {/* Both forms show the shared error. Only one announces it. */}
          {error ? (
            <p className="admin-error seed-error" role={params.uploadOnly ? 'alert' : undefined}>
              {strings(error)}
            </p>
          ) : null}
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
