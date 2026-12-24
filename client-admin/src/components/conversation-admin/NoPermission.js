// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

import strings from '../../strings/strings'

const NoPermission = () => {
  return (
    <div id="no-permission-warning" className="nav-denied" role="alert">
      <h1 className="nav-denied-message">{strings('no_permission')}</h1>
    </div>
  )
}

export default NoPermission
