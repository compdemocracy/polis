// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

import { useRef } from 'react'
import PropTypes from 'prop-types'
import { Link } from 'theme-ui'

const Comment = ({
  comment,
  acceptClickHandler,
  rejectClickHandler,
  toggleIsMetaHandler,
  acceptButton,
  acceptButtonText,
  rejectButton,
  rejectButtonText,
  isMetaCheckbox
}) => {
  const isMetaRef = useRef(null)

  const onAcceptClicked = () => {
    acceptClickHandler(comment)
  }

  const onRejectClicked = () => {
    rejectClickHandler(comment)
  }

  const onIsMetaClicked = async () => {
    toggleIsMetaHandler(comment, isMetaRef.current.checked)
  }

  return (
    <div className="mod-row" data-testid="pending-comment">
      <div className="mod-copy">
        <span className="mod-flag">
          {comment.active
            ? null
            : 'Comment flagged by Polis Auto Moderator API. Comment not shown to participants. Accept to override.'}
        </span>
        <span className="mod-text">{comment.txt}</span>
      </div>
      <div className="mod-controls">
        <div className="mod-actions">
          {acceptButton ? (
            <button className="admin-button mod-decision" onClick={onAcceptClicked}>
              {acceptButtonText}
            </button>
          ) : null}
          {rejectButton ? (
            <button
              className="admin-button mod-decision"
              onClick={onRejectClicked}
              data-testid="reject-comment">
              {rejectButtonText}
            </button>
          ) : null}
        </div>
        <div className="mod-meta">
          <Link className="mod-meta-link" target="_blank" href="https://compdemocracy.org/metadata">
            {isMetaCheckbox ? 'metadata' : null}
          </Link>
          {isMetaCheckbox ? (
            <input
              type="checkbox"
              label="metadata"
              ref={isMetaRef}
              checked={comment.is_meta}
              onChange={onIsMetaClicked}
            />
          ) : null}
        </div>
      </div>
    </div>
  )
}

Comment.propTypes = {
  acceptClickHandler: PropTypes.func,
  rejectClickHandler: PropTypes.func,
  toggleIsMetaHandler: PropTypes.func,
  acceptButton: PropTypes.bool,
  acceptButtonText: PropTypes.string,
  rejectButton: PropTypes.bool,
  rejectButtonText: PropTypes.string,
  isMetaCheckbox: PropTypes.bool,
  comment: PropTypes.shape({
    active: PropTypes.bool,
    txt: PropTypes.string,
    is_meta: PropTypes.bool
  })
}

export default Comment
