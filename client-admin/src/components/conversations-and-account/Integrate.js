// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

import Url from '../../util/url'
import { useUser } from '../../util/auth'

const Integrate = () => {
  const userContext = useUser()
  const userSiteId =
    userContext?.user === null ? '__loading, try refreshing__' : userContext?.user?.site_ids?.[0]

  const snippet = `
    <div
      class="polis"
      data-page_id="PAGE_ID"
      data-site_id="${userSiteId}">
    </div>
    <script async src="${Url.urlPrefix}embed.js"></script>
  `

  return (
    <div className="account-integrate">
      <div>
        <h3 className="account-title">Integrate</h3>
        <div className="account-embed-layout">
          <div className="account-guide">
            <p className="account-guide-intro">
              Copy and paste this code into your content management template.
            </p>
            <ul>
              <li>
                Use a unique <code>PAGE_ID</code> for each page. Keep it the same over time.
              </li>
              <li>The first time the embed loads, it creates a conversation for that page.</li>
              <li>
                When the page loads again, <code>data-page_id</code> tells Polis which conversation
                to show.
              </li>
            </ul>
          </div>
          <div className="account-embed">
            <h4 className="account-embed-title">Embed code</h4>
            <pre className="account-snippet">{snippet}</pre>
          </div>
        </div>
      </div>
    </div>
  )
}

export default Integrate
