// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

import Spinner from '../framework/Spinner'
import { useUser } from '../../util/auth'

const Account = () => {
  const userContext = useUser()
  const hname = userContext?.user?.hname
  const email = userContext?.user?.email

  return (
    <main className="admin-account">
      <h1 className="account-title">Account</h1>
      {hname ? (
        <>
          <p className="account-greeting">Hi {hname.split(' ')[0]}!</p>
          <dl className="account-details">
            <div className="account-row">
              <dt>Name</dt>
              <dd>
                <bdi>{hname}</bdi>
              </dd>
            </div>
            <div className="account-row">
              <dt>Email</dt>
              <dd>
                {email ? (
                  <bdi className="account-email" dir="ltr">
                    {email}
                  </bdi>
                ) : (
                  <span className="admin-muted">No email address</span>
                )}
              </dd>
            </div>
          </dl>
        </>
      ) : (
        <Spinner />
      )}
    </main>
  )
}

export default Account
