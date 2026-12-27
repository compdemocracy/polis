import { importErrorMessage } from '../../util/importError'
// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

import { useRef, useState } from 'react'
import { useConversationData } from '../../util/conversation_data'
import ModerateCommentsSeed from './ModerateCommentSeed'
import Spinner from '../framework/Spinner'
import PolisNet from '../../util/net'

const BYODConfig = () => {
  const conversationData = useConversationData()
  const { loading } = conversationData
  const topicRef = useRef(null)
  const descriptionRef = useRef(null)
  // eslint-disable-next-line no-unused-vars
  const [onComplete, setOnComplete] = useState(false)
  const [importSuccessful, setImportSuccessful] = useState(false)
  const [voteSubmissionLoading, setVoteSubmissionLoading] = useState(false)
  const [voteSubmissionError, setVoteSubmissionError] = useState(null)
  const [csvText, setCsvText] = useState(undefined)
  const handleFileChange = (e) => {
    const file = e.target.files[0]
    // Check if file size is > 50MB (50 * 1024 * 1024 bytes)
    if (!file || file.size > 50 * 1024 * 1024) {
      alert('File is too big! Maximum size is 50MB.')
      return
    }

    const reader = new FileReader()
    reader.onload = (event) => {
      const text = event.target.result
      setCsvText(text)
    }
    reader.readAsText(file)
  }

  const handleSubmitVotesBulk = () => {
    setVoteSubmissionLoading(true)
    PolisNet.polisPost('/api/v3/votes-bulk', {
      csv: csvText,
      conversation_id: conversationData.conversation_id
    })
      .then(
        (res) => {
          setVoteSubmissionLoading(false)
          setCsvText(undefined)
          setImportSuccessful(true)
        },
        (err) => setVoteSubmissionError(importErrorMessage(err))
      )
      .finally(() => setVoteSubmissionLoading(false))
  }

  if (loading && !topicRef.current && !descriptionRef.current) {
    return <Spinner />
  }

  return (
    <div className="admin-import">
      <div className="admin-title">
        <h3 className="import-title">Import</h3>
      </div>
      {importSuccessful ? (
        <span className="import-complete">
          Your import was successful. You will receive an email once the job is completed.
        </span>
      ) : (
        <>
          <div className="import-intro">
            <span>
              Upload comments first, then votes. We’ll email you when the imported data is ready for
              reporting.
            </span>
          </div>

          <div className="import-step">
            <span className="import-number" aria-hidden="true">
              1
            </span>
            <div className="import-body">
              <h6 className="import-heading">Import comments</h6>
              <ModerateCommentsSeed
                params={{
                  conversation_id: conversationData.conversation_id,
                  uploadOnly: true,
                  setOnComplete: () => setOnComplete(true)
                }}
              />
            </div>
          </div>
          <div className="import-step">
            <span className="import-number" aria-hidden="true">
              2
            </span>
            <div className="import-body">
              <h6 className="import-heading">
                Match each <code>comment_id</code> to an <code>original_id</code> in your comments
                file. The votes file can be up to 50 MB.
              </h6>
              <span className="import-format-label">CSV format</span>
              <pre className="import-example">
                <code>
                  vote_id,user_id,vote_value,timestamp,comment_id
                  <br />
                  b0eebc99-9c0b-4ef8-bb6d-6bb9bd380a22,user_beta,-1,2025-01-01T10:05:00Z,550e8400-e29b-41d4-a716-446655440000
                  <br />
                  c0eebc99-9c0b-4ef8-bb6d-6bb9bd380a33,user_gamma,0,2025-01-01T10:10:00Z,550e8400-e29b-41d4-a716-446655440000
                </code>
              </pre>
              <span className="import-help">
                vote_value MUST follow the pattern: 1 = agree, -1 = disagree, 0 = neutral/pass
              </span>
              <br />
              <span className="import-help">
                Optionally, the file may declare this sign on a <code># vote-convention:</code>{' '}
                first line before the header. Files that declare any other sign are refused. See{' '}
                <a
                  className="admin-link"
                  href="https://github.com/compdemocracy/polis/blob/edge/docs/export-format.md">
                  docs/export-format.md
                </a>
                .
              </span>
              <br />
              <div className="import-controls">
                <input
                  className="import-file"
                  onChange={handleFileChange}
                  type="file"
                  id="csvFile"
                  accept=".csv"></input>
                <button
                  className="admin-button admin-primary"
                  disabled={voteSubmissionLoading || !csvText}
                  onClick={handleSubmitVotesBulk}
                  data-testid="upload-csv-button">
                  Upload votes
                </button>
              </div>
              {voteSubmissionError ? (
                <span className="admin-error import-error">{voteSubmissionError}</span>
              ) : null}
            </div>
          </div>
        </>
      )}
    </div>
  )
}

export default BYODConfig
