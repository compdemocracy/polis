/* eslint-disable */
// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

import { Heading, Flex, Box } from 'theme-ui'
import { Routes, Route, Link, useParams, useLocation } from 'react-router-dom'
import React, { useEffect, useRef } from 'react'

import {
  POLIS2_NO,
  POLIS2_UNKNOWN,
  POLIS2_UNKNOWN_TEXT,
  POLIS2_YES,
  usePolis2Access
} from '../../../util/polis2Access'
import { POLIS2_SIGNUP_PATH, polis2Signup } from '../../../util/polis2Signup'
import { useConversationData } from '../../../util/conversation_data'
import ProximityVisualization from './ProximityVisualization'
import TopicDetail from './TopicDetail'
import TopicStats from './TopicStats'
import TopicTree from './TopicTree'

const pollFrequency = 60000

const TopicModeration = () => {
  const params = useParams()
  const location = useLocation()
  const conversationData = useConversationData()
  const getTopicsRepeatedly = useRef(null)
  const polis2Access = usePolis2Access()

  const loadTopics = () => {
    // Dispatch actions to load topics data
    // TODO: Implement actions for loading topic moderation data
    console.log('Loading topics for conversation:', params.conversation_id)
  }

  useEffect(() => {
    loadTopics()
    // Temporarily disable polling to debug crash
    // getTopicsRepeatedly.current = setInterval(() => {
    //   loadTopics()
    // }, pollFrequency)

    return () => {
      clearInterval(getTopicsRepeatedly.current)
    }
  }, [params.conversation_id])

  // Check if conversationData is still loading
  if (!conversationData || conversationData.loading) {
    return (
      <Box sx={{ textAlign: 'center', py: 4 }}>
        <div>Loading...</div>
      </Box>
    )
  }

  const { conversation_id } = params
  const baseUrl = `/m/${conversation_id}/topics`
  const url = location.pathname.split('/')[4]

  return (
    <Box>
      <Heading
        as="h3"
        sx={{
          fontSize: [3, null, 4],
          lineHeight: 'body',
          mb: [3, null, 4]
        }}>
        Topic Moderation
      </Heading>
      {polis2Access === POLIS2_YES && (
        <Flex sx={{ mb: [4], gap: [2, 3, 4], flexWrap: 'wrap' }}>
          <Link
            sx={{
              variant: url ? 'links.nav' : 'links.activeNav',
              whiteSpace: 'nowrap'
            }}
            to={baseUrl}>
            Topics Tree
          </Link>
          <Link
            sx={{
              variant: url === 'proximity' ? 'links.activeNav' : 'links.nav',
              whiteSpace: 'nowrap'
            }}
            to={`${baseUrl}/proximity`}>
            Proximity Map
          </Link>
          <Link
            sx={{
              variant: url === 'stats' ? 'links.activeNav' : 'links.nav',
              whiteSpace: 'nowrap'
            }}
            to={`${baseUrl}/stats`}>
            Statistics
          </Link>
        </Flex>
      )}
      {polis2Access === POLIS2_NO && (
        <>
          <h3>Topic moderation is not enabled for this conversation.</h3>
          {polis2Signup() && (
            <p>
              <Link to={POLIS2_SIGNUP_PATH}>Polis 2</Link>
            </p>
          )}
        </>
      )}
      {polis2Access === POLIS2_UNKNOWN && <p>{POLIS2_UNKNOWN_TEXT}</p>}
      {polis2Access === POLIS2_YES && (
        <Box>
          <Routes>
            <Route path="/" element={<TopicTree conversation_id={conversation_id} />} />
            <Route path="proximity" element={<ProximityVisualization />} />
            <Route path="stats" element={<TopicStats conversation_id={conversation_id} />} />
            <Route path="topic/:topicKey" element={<TopicDetail />} />
          </Routes>
        </Box>
      )}
    </Box>
  )
}

export default TopicModeration
