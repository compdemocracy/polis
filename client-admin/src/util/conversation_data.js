import { createContext, useContext, useEffect } from 'react'
import { useSelector } from 'react-redux'
import PropTypes from 'prop-types'

const ConversationDataContext = createContext(null)

// Keep a switch responsive when more than one change is waiting on a PUT.
export const pendingChange = (data, field) => {
  const changes = data?.pending || []
  for (let i = changes.length - 1; i >= 0; i--) {
    if (changes[i].field === field) return changes[i]
  }
}

export const settingValue = (data, field) => pendingChange(data, field)?.value ?? data?.[field]

// Every value a setting can hold until its waiting changes are answered: the
// saved one and each one requested, since any of them may be saved or refused.
export const possibleSettingValues = (data, field) => [
  data?.[field],
  ...(data?.pending || []).filter((change) => change.field === field).map((change) => change.value)
]

export const ConversationDataProvider = ({ children }) => {
  const conversationData = useSelector((state) => state.conversationData)
  const unsaved = Boolean(
    conversationData?.pending?.length || Object.keys(conversationData?.drafts || {}).length
  )

  useEffect(() => {
    if (!unsaved) return
    const warn = (event) => {
      event.preventDefault()
      event.returnValue = true
    }
    window.addEventListener('beforeunload', warn)
    return () => window.removeEventListener('beforeunload', warn)
  }, [unsaved])

  return (
    <ConversationDataContext.Provider value={conversationData}>
      {children}
    </ConversationDataContext.Provider>
  )
}

ConversationDataProvider.propTypes = {
  children: PropTypes.node.isRequired
}

export const useConversationData = () => {
  const context = useContext(ConversationDataContext)
  if (context === undefined) {
    throw new Error('useConversationData must be used within a ConversationDataProvider')
  }
  return context
}
