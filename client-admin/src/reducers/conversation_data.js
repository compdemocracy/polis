// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

import * as types from '../actions'

const initialState = {
  loading: false,
  error: null,
  pending: [],
  drafts: {},
  draftRevisions: {},
  saveErrors: {}
}

const conversationData = (state = initialState, action) => {
  switch (action.type) {
    case types.REQUEST_CONVERSATION_DATA:
      return {
        ...initialState,
        conversation_id: action.data.conversation_id,
        loading: true
      }
    case types.CONVERSATION_DATA_FETCH_ERROR:
      return { ...state, loading: false, loadFailed: true, error: action.data }
    case types.RECEIVE_CONVERSATION_DATA:
      return { ...state, ...action.data, loading: false, error: null }
    case types.CONVERSATION_DATA_RESET:
      return initialState
    case types.OPTIMISTIC_CONVERSATION_DATA_UPDATE:
      if (action.conversation_id !== state.conversation_id) return state
      return {
        ...state,
        [action.field]: action.value,
        drafts: { ...state.drafts, [action.field]: action.value },
        draftRevisions: {
          ...state.draftRevisions,
          [action.field]: (state.draftRevisions?.[action.field] || 0) + 1
        }
      }
    case types.UPDATE_CONVERSATION_DATA_STARTED: {
      if (action.conversation_id !== state.conversation_id) return state
      const { field, value } = action
      const saveErrors = { ...state.saveErrors }
      delete saveErrors[field]
      return {
        ...state,
        pending: [...(state.pending || []), { field, value }],
        loading: true,
        saveErrors,
        error: Object.values(saveErrors)[0] || null
      }
    }
    case types.UPDATE_CONVERSATION_DATA_SUCCESS:
    case types.UPDATE_CONVERSATION_DATA_ERROR: {
      if (action.conversation_id !== state.conversation_id || !state.pending?.length) return state
      const pending = state.pending.slice(1)
      const drafts = { ...state.drafts }
      const saveErrors = { ...state.saveErrors }
      const saved = action.type === types.UPDATE_CONVERSATION_DATA_SUCCESS
      if (saved) {
        // Never replace text being typed with an earlier server response, even
        // when an older edit submitted the same text.
        if (state.draftRevisions?.[action.field] === action.revision) delete drafts[action.field]
        delete saveErrors[action.field]
      } else {
        saveErrors[action.field] = action.data
      }
      return {
        ...state,
        ...(saved ? action.data : {}),
        ...drafts,
        drafts,
        pending,
        loading: pending.length > 0,
        saveErrors,
        error: Object.values(saveErrors)[0] || null
      }
    }
    default:
      return state
  }
}

export default conversationData
