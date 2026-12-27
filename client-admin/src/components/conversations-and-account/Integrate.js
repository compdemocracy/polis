// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

import { useRef, useState } from 'react'

import Url from '../../util/url'
import { useUser } from '../../util/auth'

const buildSnippet = (siteId) => `<div
  class="polis"
  data-page_id="PAGE_ID"
  data-site_id="${siteId}">
</div>
<script async src="${Url.urlPrefix}embed.js"></script>`

const Integrate = () => {
  const userContext = useUser()
  const codeRef = useRef(null)
  const [feedback, setFeedback] = useState('')

  const user = userContext?.user
  const userSiteId = user?.site_ids?.[0]
  const snippet = userSiteId ? buildSnippet(userSiteId) : null

  const selectCode = () => {
    const selection = window.getSelection()
    if (!selection || !codeRef.current) return false
    selection.selectAllChildren(codeRef.current)
    return true
  }

  const handleCopy = async () => {
    // Clear first so that a repeated result is announced again.
    setFeedback('')
    try {
      // The clipboard API is missing on insecure origins and can be refused by the browser.
      await navigator.clipboard.writeText(snippet)
      setFeedback('Code copied')
    } catch {
      setFeedback(
        selectCode()
          ? 'Could not copy automatically. The code is selected: use Copy in your browser.'
          : 'Could not copy automatically. Select the code and copy it.'
      )
    }
  }

  return (
    <main className="account-integrate">
      <h1 className="account-title">Integrate</h1>
      <div className="account-embed-layout">
        <div className="account-guide">
          <p className="account-guide-intro">
            Copy and paste this code into your content management template.
          </p>
          <p>
            Use a unique <code>PAGE_ID</code> for each page. Keep it the same over time.
          </p>
          <p>The first time the embed loads, it creates a conversation for that page.</p>
          <p>
            When the page loads again, <code>data-page_id</code> tells Polis which conversation to
            show.
          </p>
        </div>
        <section className="account-embed" aria-labelledby="account-embed-title">
          <div className="account-embed-head">
            <h2 id="account-embed-title" className="account-embed-title">
              Embed code
            </h2>
            {snippet ? (
              <button type="button" className="admin-button admin-primary" onClick={handleCopy}>
                Copy code
              </button>
            ) : null}
          </div>
          {snippet ? (
            <pre className="account-snippet">
              <code ref={codeRef}>{snippet}</code>
            </pre>
          ) : null}
          <p className="admin-note account-feedback" role="status">
            {snippet
              ? feedback
              : user
                ? 'No site ID is available for this account.'
                : 'Loading site ID… If it does not appear, try refreshing.'}
          </p>
        </section>
      </div>
    </main>
  )
}

export default Integrate
