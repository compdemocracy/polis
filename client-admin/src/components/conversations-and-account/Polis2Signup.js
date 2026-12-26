// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

import { polis2Signup } from '../../util/polis2Signup'

const Polis2Signup = () => {
  const signup = polis2Signup()
  if (!signup) return null

  return (
    <main className="admin-account account-polis2">
      <h1 className="account-title">Polis 2</h1>
      <p>{signup.body}</p>
      <p>
        <a className="admin-link" href={signup.address} target="_blank" rel="noopener noreferrer">
          {signup.link}
        </a>
      </p>
    </main>
  )
}

export default Polis2Signup
