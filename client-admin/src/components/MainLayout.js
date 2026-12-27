// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

import { Flex, Box } from 'theme-ui'
import { Outlet, matchPath, useLocation } from 'react-router'
import InteriorHeader from './InteriorHeader'
import useOpsAccess from './ops/useOpsAccess'
import '../styles/admin.css'

const MainLayout = () => {
  // Shown only after the server answers 200 to /api/v3/ops/whoami.
  const { ops } = useOpsAccess()
  const { pathname } = useLocation()

  // Operations and About keep their existing content area and typography.
  if (matchPath('/ops/*', pathname) || matchPath('/home/about', pathname)) {
    return (
      <>
        <div className="admin-shell">
          <InteriorHeader ops={ops} />
        </div>
        <Flex sx={{ width: '100%', maxWidth: '100vw', overflowX: 'hidden' }}>
          <Box
            sx={{
              p: [2, 3, 4],
              flex: '1 1 auto',
              maxWidth: ['100%', '100%', '65em'],
              width: '100%',
              minWidth: 0,
              mx: [0, 0, 4],
              overflowX: 'auto', // Allow horizontal scroll if content needs it
              wordWrap: 'break-word',
              overflowWrap: 'break-word'
            }}>
            <Outlet />
          </Box>
        </Flex>
      </>
    )
  }

  return (
    <div className="admin-shell">
      <InteriorHeader ops={ops}>
        {matchPath('/m/:conversation_id/*', pathname) ? (
          <Outlet />
        ) : (
          <div className="admin-width shell-content">
            <Outlet />
          </div>
        )}
      </InteriorHeader>
    </div>
  )
}

export default MainLayout
