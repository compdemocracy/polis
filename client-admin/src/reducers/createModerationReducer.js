/**
 * Factory function to create moderation reducers for unmoderated, accepted, or rejected comments
 * @param {string} requestType - Action type for request (e.g., REQUEST_UNMODERATED_COMMENTS)
 * @param {string} receiveType - Action type for receive (e.g., RECEIVE_UNMODERATED_COMMENTS)
 * @param {string} commentsKey - Key name for comments in state (e.g., 'unmoderated_comments')
 * @returns {Function} Redux reducer function
 */
const createModerationReducer = (requestType, receiveType, commentsKey) => {
  return (
    state = {
      conversation_id: null,
      loading: false,
      [commentsKey]: null,
      pagination: null
    },
    action
  ) => {
    switch (action.type) {
      case requestType:
        // Rows of another conversation are dropped as soon as this one is requested.
        if (action.conversation_id !== state.conversation_id) {
          return {
            conversation_id: action.conversation_id,
            loading: true,
            [commentsKey]: null,
            pagination: null
          }
        }
        return Object.assign({}, state, {
          loading: true
        })
      case receiveType:
        // A response for a conversation that is no longer the one requested is ignored.
        if (action.conversation_id !== state.conversation_id) return state
        // Handle both legacy array format and new paginated format
        if (Array.isArray(action.data)) {
          // Legacy format - no pagination
          return Object.assign({}, state, {
            loading: false,
            [commentsKey]: action.data,
            pagination: null
          })
        } else {
          // New paginated format
          return Object.assign({}, state, {
            loading: false,
            [commentsKey]: action.data.comments || [],
            pagination: action.data.pagination || null
          })
        }
      default:
        return state
    }
  }
}

// The queue as stored, or an empty queue while it holds another conversation's rows.
const emptyQueue = {
  loading: true,
  pagination: null,
  unmoderated_comments: null,
  accepted_comments: null,
  rejected_comments: null
}
export const selectModerationQueue = (state, key) => {
  const queue = state[key]
  return queue?.conversation_id === state.conversationData?.conversation_id ? queue : emptyQueue
}

export default createModerationReducer
