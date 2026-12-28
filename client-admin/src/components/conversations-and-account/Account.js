// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

import Spinner from '../framework/Spinner'
import { useUser } from '../../util/auth'

const Account = () => {
  const userContext = useUser()

  const buildAccountMarkup = () => {
    return (
      <>
        <div className="admin-account">
          <h3 className="account-title">Account</h3>
          <p className="account-greeting">Hi {userContext?.user?.hname?.split(' ')[0]}!</p>
          <dl className="account-details">
            <div className="account-row">
              <dt>Name</dt>
              <dd>{userContext?.user?.hname}</dd>
            </div>
            <div className="account-row">
              <dt>Email</dt>
              <dd>{userContext?.user?.email}</dd>
            </div>
          </dl>
        </div>
      </>
    )
  }

  return <div>{userContext?.user?.hname ? buildAccountMarkup() : <Spinner />}</div>
}

export default Account
