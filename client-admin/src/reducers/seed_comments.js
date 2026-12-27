// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

import * as types from '../actions'

const unsent = { seedText: '', loading: false, error: false, success: false }

// The text, and the state of its submission, kept for each conversation by its id.
export const selectSeedComment = (state, conversation_id) =>
  state.seed_comments[conversation_id] || unsent

const seed_comments = (state = {}, action) => {
  const { conversation_id } = action
  const current = state[conversation_id] || unsent
  const update = (changes) => ({ ...state, [conversation_id]: { ...current, ...changes } })
  switch (action.type) {
    case types.SEED_COMMENT_LOCAL_UPDATE:
      // While a submission is outstanding its text is the text that was sent.
      if (current.loading) return state
      return update({ seedText: action.text, loading: false, error: false, success: false })
    case types.SUBMIT_SEED_COMMENT:
      return update({ loading: true, error: false, success: false })
    case types.SUBMIT_SEED_COMMENT_SUCCESS:
      return update({ loading: false, seedText: '', error: false, success: true })
    case types.SUBMIT_SEED_COMMENT_ERROR:
      return update({ loading: false, error: action.data.responseText, success: false })
    default:
      return state
  }
}

export default seed_comments
