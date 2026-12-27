// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

import { useEffect, useRef, useState } from 'react'
import { useAuth } from 'react-oidc-context'
import { useNavigate } from 'react-router'
import { conversationSavesSettled } from '../../actions'
import { setOidcTokenGetter } from '../../util/net'

const SignOut = () => {
  const auth = useAuth()
  const navigate = useNavigate()
  const [isSigningOut, setIsSigningOut] = useState(false)
  const [error, setError] = useState(null)
  // Leaving this page (browser Back) while queued saves are sent cancels the sign-out.
  const onPage = useRef(true)

  useEffect(() => {
    onPage.current = true
    return () => {
      onPage.current = false
    }
  }, [])

  useEffect(() => {
    const performSignout = async () => {
      if (isSigningOut || error) return

      try {
        setIsSigningOut(true)
        setError(null)

        // Send any queued settings change while the sign-in is still valid
        await conversationSavesSettled()
        if (!onPage.current) return

        // Clear the token getter first to prevent any new API calls
        setOidcTokenGetter(null)

        // Clear all storage
        localStorage.clear()
        sessionStorage.clear()

        // Always try to remove user locally first
        await auth.removeUser()

        // The OIDC simulator does not include "end_session_endpoint" in the discovery document,
        // so we need to handle signout manually for dev environment
        if (process.env.AUTH_CLIENT_ID === 'dev-client-id') {
          // For dev environment, just redirect after local cleanup
          window.location.href = '/home2'
        } else {
          // For production, try the proper signout redirect
          try {
            await auth.signoutRedirect({
              post_logout_redirect_uri: `${window.location.origin}/home2`
            })
          } catch {
            // If signout redirect fails, fallback to manual redirect
            window.location.href = '/home2'
          }
        }
      } catch (err) {
        console.error('Signout error:', err)
        setError(err.message || 'Signout failed')

        // Force redirect to home page after a delay
        setTimeout(() => {
          window.location.href = '/home2'
        }, 1500)
      }
    }

    performSignout()
  }, [auth, navigate, isSigningOut, error])

  if (error) {
    return (
      <div style={{ padding: '20px', textAlign: 'center' }}>
        <div>Signout error: {error}</div>
        <div>Redirecting to home page...</div>
      </div>
    )
  }

  return <div>Signing out...</div>
}

export default SignOut
