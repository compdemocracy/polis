import { useDispatch } from 'react-redux'
import { useId } from 'react'
import PropTypes from 'prop-types'

import { handleConversationDataUpdate } from '../../actions'
import { settingValue, useConversationData } from '../../util/conversation_data'

export const CheckboxField = ({ field, label = '', children, isIntegerBool = false }) => {
  const id = useId()
  const nameId = `${id}-name`
  const noteId = `${id}-note`
  const conversationData = useConversationData()
  const dispatch = useDispatch()
  const value = settingValue(conversationData, field)
  const failed = Boolean(conversationData.saveErrors?.[field])

  const handleChange = (event) => {
    const { checked } = event.target
    dispatch(
      handleConversationDataUpdate(
        conversationData,
        field,
        isIntegerBool ? Number(checked) : checked
      )
    )
  }

  // Without a label, the description is the visible and accessible name.
  return (
    <label className="config-setting" htmlFor={id}>
      <span className="config-setting-copy">
        {label ? (
          <span id={nameId} className="config-setting-name">
            {label}
          </span>
        ) : null}
        <span id={noteId} className={label ? 'config-setting-note' : 'config-setting-name'}>
          {children}
        </span>
        {failed && (
          <span className="admin-error" id={`${id}-error`} role="alert">
            Couldn’t save this setting. Try again.
          </span>
        )}
      </span>
      <input
        id={id}
        className="config-switch"
        type="checkbox"
        data-testid={field}
        aria-labelledby={label ? nameId : noteId}
        aria-describedby={failed ? `${id}-error` : label ? noteId : undefined}
        checked={isIntegerBool ? Number(value) === 1 : Boolean(value)}
        onChange={handleChange}
      />
    </label>
  )
}
CheckboxField.propTypes = {
  field: PropTypes.string.isRequired,
  label: PropTypes.string,
  children: PropTypes.string.isRequired,
  isIntegerBool: PropTypes.bool
}
