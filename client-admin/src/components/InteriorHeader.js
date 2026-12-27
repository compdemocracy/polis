import PropTypes from 'prop-types'
import { Link } from 'react-router'
import Logomark from './framework/Logomark'
// import DonationBanner from './conversation-admin/DonationBanner'

// The bar's children (the layout's destinations) follow the sign-out link in
// the document, as they always have; the stylesheet draws them before it.
const InteriorHeader = ({ children }) => {
  return (
    <header className="shell-header">
      <nav className="admin-width shell-bar" aria-label="Primary">
        <Link className="shell-brand" to="/">
          <span className="shell-mark">
            <Logomark fill="currentColor" />
          </span>
          Polis
        </Link>
        <Link id="signoutLink" className="shell-link shell-signout" to="/signout">
          Sign out
        </Link>
        {children}
      </nav>
      {/* <DonationBanner /> */}
    </header>
  )
}

InteriorHeader.propTypes = {
  children: PropTypes.node
}

export default InteriorHeader
