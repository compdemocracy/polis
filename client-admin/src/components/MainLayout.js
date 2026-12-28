// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

import { Outlet, Link, matchPath, useLocation } from 'react-router'
import InteriorHeader from './InteriorHeader'
import useOpsAccess from './ops/useOpsAccess'
import { POLIS2_SIGNUP_PATH, polis2Signup } from '../util/polis2Signup'
import '../styles/admin.css'

const MainLayout = () => {
  // Shown only after the server answers 200 to /api/v3/ops/whoami.
  const { ops } = useOpsAccess()
  const { pathname } = useLocation()

  // Styling only: the outlet below stays in one place for every route.
  const isCurrent = (...paths) => paths.some((path) => matchPath(path, pathname))
  const linkClass = (...paths) =>
    isCurrent(...paths) ? 'shell-link shell-link-current' : 'shell-link'
  // Operations and About keep their existing content area and typography.
  const keepsTheme = isCurrent('/ops/*', '/home/about')
  const contentClass = keepsTheme
    ? 'shell-legacy-content'
    : isCurrent('/m/:conversation_id/*')
      ? undefined
      : 'admin-width shell-content'

  return (
    <div>
      <div className="admin-shell">
        <InteriorHeader>
          <div className="shell-links">
            <Link className={linkClass('/', '/conversations')} to={`/`}>
              Conversations
            </Link>
            <Link className={linkClass('/integrate')} to={`/integrate`}>
              Integrate
            </Link>
            <Link className={linkClass('/account')} to={`/account`}>
              Account
            </Link>
            <Link className={linkClass('/home/about')} to="/home/about">
              About
            </Link>
            {polis2Signup() ? (
              <Link className={linkClass(POLIS2_SIGNUP_PATH)} to={POLIS2_SIGNUP_PATH}>
                Polis 2
              </Link>
            ) : null}
            {ops ? (
              <Link className={linkClass('/ops/*')} to={`/ops`}>
                Operations
              </Link>
            ) : null}
          </div>
        </InteriorHeader>
      </div>
      <div className={keepsTheme ? undefined : 'admin-shell'}>
        <div className={contentClass}>
          <Outlet />
        </div>
      </div>
    </div>
  )
}

export default MainLayout
