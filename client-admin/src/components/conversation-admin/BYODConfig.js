// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

import { useState } from 'react'
import { importErrorMessage } from '../../util/importError'
import { useCsvFile } from './useCsvFile'
import { useConversationData } from '../../util/conversation_data'
import ModerateCommentsSeed from './ModerateCommentSeed'
import Spinner from '../framework/Spinner'
import PolisNet from '../../util/net'

const BYODConfig = () => {
  const conversationData = useConversationData()
  const { loading } = conversationData
  const [importSuccessful, setImportSuccessful] = useState(false)
  const [voteSubmissionLoading, setVoteSubmissionLoading] = useState(false)
  const [voteSubmissionError, setVoteSubmissionError] = useState(null)
  const { csvText, selectFile, fileError } = useCsvFile(50)

  const handleSubmitVotesBulk = () => {
    setVoteSubmissionError(null)
    setVoteSubmissionLoading(true)
    PolisNet.polisPost('/api/v3/votes-bulk', {
      csv: csvText,
      conversation_id: conversationData.conversation_id
    })
      .then(
        () => setImportSuccessful(true),
        (err) => setVoteSubmissionError(importErrorMessage(err))
      )
      .finally(() => setVoteSubmissionLoading(false))
  }

  if (loading) {
    return <Spinner />
  }

  return (
    <div className="admin-import">
      <div className="admin-title">
        <h1>Import</h1>
      </div>
      {importSuccessful ? (
        <p className="import-complete" role="status">
          Your import was successful. You will receive an email once the job is completed.
        </p>
      ) : (
        <>
          <p className="import-intro">
            Upload comments first, then votes. We’ll email you when the imported data is ready for
            reporting.
          </p>

          <section className="import-step" aria-labelledby="import-comments-heading">
            <span className="import-number" aria-hidden="true">
              1
            </span>
            <h2 id="import-comments-heading">Import comments</h2>
            <div className="import-body">
              <ModerateCommentsSeed
                params={{
                  conversation_id: conversationData.conversation_id,
                  uploadOnly: true
                }}
              />
            </div>
          </section>

          <section className="import-step" aria-labelledby="import-votes-heading">
            <span className="import-number" aria-hidden="true">
              2
            </span>
            <h2 id="import-votes-heading">Import votes</h2>
            <div className="import-body">
              <div id="import-votes-help">
                <p className="import-help">
                  Match each <code>comment_id</code> to an <code>original_id</code> in your comments
                  file. The votes file can be up to 50 MB.
                </p>
                <p className="import-help">
                  vote_value MUST follow the pattern: 1 = agree, -1 = disagree, 0 = neutral/pass
                </p>
              </div>
              <details className="import-format">
                <summary>CSV format</summary>
                <pre>
                  <code>
                    vote_id,user_id,vote_value,timestamp,comment_id
                    <br />
                    b0eebc99-9c0b-4ef8-bb6d-6bb9bd380a22,user_beta,-1,2025-01-01T10:05:00Z,550e8400-e29b-41d4-a716-446655440000
                    <br />
                    c0eebc99-9c0b-4ef8-bb6d-6bb9bd380a33,user_gamma,0,2025-01-01T10:10:00Z,550e8400-e29b-41d4-a716-446655440000
                  </code>
                </pre>
                <p className="import-help">
                  Optionally, the file may declare this sign on a <code># vote-convention:</code>{' '}
                  first line before the header. Files that declare any other sign are refused. See{' '}
                  <a
                    className="admin-link"
                    href="https://github.com/compdemocracy/polis/blob/edge/docs/export-format.md">
                    docs/export-format.md
                  </a>
                  .
                </p>
              </details>
              <div className="import-controls">
                <label className="import-file">
                  <span>Votes CSV</span>
                  <input
                    disabled={voteSubmissionLoading}
                    onChange={(event) => {
                      setVoteSubmissionError(null)
                      selectFile(event)
                    }}
                    type="file"
                    id="votes-csv"
                    accept=".csv"
                    aria-describedby="import-votes-help"
                  />
                </label>
                <button
                  type="button"
                  className="admin-button admin-primary"
                  disabled={voteSubmissionLoading || !csvText}
                  onClick={handleSubmitVotesBulk}
                  data-testid="upload-votes-button">
                  {voteSubmissionLoading ? 'Uploading…' : 'Upload votes'}
                </button>
              </div>
              {fileError || voteSubmissionError ? (
                <p className="admin-error import-error" role="alert">
                  {fileError || voteSubmissionError}
                </p>
              ) : null}
            </div>
          </section>
        </>
      )}
    </div>
  )
}

export default BYODConfig
