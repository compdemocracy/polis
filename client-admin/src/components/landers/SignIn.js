// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

import PropTypes from 'prop-types'
import { Navigate, useLocation } from 'react-router'
import { Heading, Box, Button } from 'theme-ui'
import StaticLayout from './lander-layout'
import { polis2SignupReturn } from '../../util/polis2Signup'

import { useAuth } from 'react-oidc-context'

const SignIn = ({ authed, returnTo }) => {
  const auth = useAuth()
  const { state } = useLocation()
  // Unset for every route but the Polis 2 sign-up screen (see polis2SignupReturn).
  const back = returnTo || polis2SignupReturn(state)

  const drawLoginForm = () => {
    return (
      <Box>
        <Button
          sx={{ my: [2] }}
          id="signinButton"
          onClick={() =>
            auth.signinRedirect({
              state: { returnTo: back || window.location.pathname }
            })
          }>
          Sign In
        </Button>
      </Box>
    )
  }

  if (authed) {
    return <Navigate to={'/'} />
  }

  return (
    <StaticLayout signInState={back ? { returnTo: back } : undefined}>
      <Box>
        <Heading as="h1" sx={{ my: [4, null, 5], fontSize: [6, null, 7] }}>
          Sign In
        </Heading>
        {drawLoginForm()}
      </Box>
    </StaticLayout>
  )
}

SignIn.propTypes = {
  authed: PropTypes.bool,
  returnTo: PropTypes.string
}

export default SignIn
