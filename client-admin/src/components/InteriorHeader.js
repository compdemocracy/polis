import { useEffect, useRef } from 'react'
import PropTypes from 'prop-types'
import { Link, matchPath, useLocation } from 'react-router'
import Logomark from './framework/Logomark'
import { POLIS2_SIGNUP_PATH, polis2Signup } from '../util/polis2Signup'
// import DonationBanner from './conversation-admin/DonationBanner'

const conversationsLink = {
  to: '/',
  label: 'Conversations',
  paths: ['/', '/conversations']
}

const siteLinks = [
  { to: '/integrate', label: 'Integrate', paths: ['/integrate'] },
  { to: '/account', label: 'Account', paths: ['/account'] },
  { to: '/home/about', label: 'About', paths: ['/home/about'] }
]

const opsLink = { to: '/ops', label: 'Operations', paths: ['/ops/*'] }

const polis2Link = { to: POLIS2_SIGNUP_PATH, label: 'Polis 2', paths: [POLIS2_SIGNUP_PATH] }

const AccountMenu = ({ links }) => {
  const menuRef = useRef(null)

  // The native disclosure handles opening. It overlays the page, so it also
  // closes on Escape and when the pointer or focus moves elsewhere.
  useEffect(() => {
    const menu = menuRef.current

    const closeFromOutside = (event) => {
      if (menu.open && !menu.contains(event.target)) {
        menu.open = false
      }
    }

    const closeOnEscape = (event) => {
      if (event.key === 'Escape' && menu.open) {
        menu.open = false
        menu.querySelector('summary').focus()
      }
    }

    document.addEventListener('pointerdown', closeFromOutside)
    document.addEventListener('focusin', closeFromOutside)
    document.addEventListener('keydown', closeOnEscape)

    return () => {
      document.removeEventListener('pointerdown', closeFromOutside)
      document.removeEventListener('focusin', closeFromOutside)
      document.removeEventListener('keydown', closeOnEscape)
    }
  }, [])

  return (
    <details className="shell-menu" ref={menuRef}>
      <summary className="shell-menu-toggle">Account</summary>
      <div className="shell-menu-panel">
        {links.map(({ to, label }) => (
          <Link key={to} className="shell-menu-link" to={to}>
            {label}
          </Link>
        ))}
      </div>
    </details>
  )
}

AccountMenu.propTypes = {
  links: PropTypes.arrayOf(
    PropTypes.shape({
      to: PropTypes.string.isRequired,
      label: PropTypes.string.isRequired
    })
  ).isRequired
}

const InteriorHeader = ({ children, ops = false }) => {
  const { pathname } = useLocation()
  const isDashboard = Boolean(matchPath('/m/:conversation_id/*', pathname))
  const secondaryLinks = [
    ...siteLinks,
    ...(polis2Signup() ? [polis2Link] : []),
    ...(ops ? [opsLink] : [])
  ]

  const isCurrent = (paths) => paths.some((path) => matchPath(path, pathname))

  return (
    <>
      <header className="shell-header">
        <nav
          className={`admin-width shell-bar ${isDashboard ? 'shell-bar-dashboard' : 'shell-bar-global'}`}
          aria-label="Primary">
          <Link className="shell-brand" to="/">
            <span className="shell-mark" aria-hidden="true">
              <Logomark fill="currentColor" />
            </span>
            Polis
          </Link>
          <div className="shell-links">
            {isDashboard ? (
              <>
                <Link className="shell-link" to={conversationsLink.to}>
                  All conversations
                </Link>
                <AccountMenu links={secondaryLinks} />
              </>
            ) : (
              [conversationsLink, ...secondaryLinks].map(({ to, label, paths }) => (
                <Link
                  key={to}
                  className="shell-link"
                  to={to}
                  aria-current={isCurrent(paths) ? 'page' : undefined}>
                  {label}
                </Link>
              ))
            )}
          </div>
          <Link id="signoutLink" className="shell-link shell-signout" to="/signout">
            Sign out
          </Link>
        </nav>
      </header>
      {/* <DonationBanner /> */}
      {children}
    </>
  )
}

InteriorHeader.propTypes = {
  children: PropTypes.node,
  ops: PropTypes.bool
}

export default InteriorHeader
