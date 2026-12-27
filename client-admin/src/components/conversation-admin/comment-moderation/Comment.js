// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

import { useId, useRef } from 'react'
import PropTypes from 'prop-types'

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
  const textId = useId()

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
    <article className="mod-row" data-testid="pending-comment">
      <div className="mod-copy">
        {comment.active ? null : (
          <p className="mod-flag">
            Comment flagged by Polis Auto Moderator API. Comment not shown to participants. Accept
            to override.
          </p>
        )}
        <p id={textId} className="mod-text" dir="auto">
          {comment.txt}
        </p>
      </div>
      <div className="mod-controls">
        <div className="mod-actions">
          {acceptButton ? (
            <button
              type="button"
              className="admin-button mod-decision"
              aria-describedby={textId}
              onClick={onAcceptClicked}>
              {acceptButtonText}
            </button>
          ) : null}
          {rejectButton ? (
            <button
              type="button"
              className="admin-button mod-decision"
              aria-describedby={textId}
              onClick={onRejectClicked}
              data-testid="reject-comment">
              {rejectButtonText}
            </button>
          ) : null}
        </div>
        {isMetaCheckbox ? (
          <label className="mod-meta">
            <input
              type="checkbox"
              ref={isMetaRef}
              checked={comment.is_meta}
              aria-describedby={textId}
              onChange={onIsMetaClicked}
            />
            <a
              className="admin-link mod-meta-link"
              target="_blank"
              rel="noreferrer"
              href="https://compdemocracy.org/metadata">
              metadata
            </a>
          </label>
        ) : null}
      </div>
    </article>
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
