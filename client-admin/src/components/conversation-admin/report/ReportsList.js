// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

import { Box } from 'theme-ui'
import { useAuth } from 'react-oidc-context'
import { useParams } from 'react-router'
import { useState, useEffect } from 'react'
import PropTypes from 'prop-types'

import { isAdminOrMod, useUser } from '../../../util/auth'
import {
  POLIS2_NO,
  POLIS2_UNKNOWN,
  POLIS2_UNKNOWN_TEXT,
  POLIS2_YES,
  usePolis2Access
} from '../../../util/polis2Access'
import { POLIS2_SIGNUP_PATH, polis2Signup } from '../../../util/polis2Signup'
import { useConversationData } from '../../../util/conversation_data'
import PolisNet from '../../../util/net'
import Url from '../../../util/url'

const modMap = {
  0: 'Showing only moderated comments',
  '-1': 'Showing moderated and unmoderated comments',
  '-2': 'Showing all comments, including those moderated out'
}

const formatTimestamp = (timestamp) => {
  const date = new Date(parseInt(timestamp))
  const now = new Date()
  const diffMs = now - date
  const diffDays = Math.floor(diffMs / (1000 * 60 * 60 * 24))
  const diffHours = Math.floor(diffMs / (1000 * 60 * 60))
  const diffMinutes = Math.floor(diffMs / (1000 * 60))

  if (diffMinutes < 60) {
    return `${diffMinutes} minute${diffMinutes !== 1 ? 's' : ''} ago`
  } else if (diffHours < 24) {
    return `${diffHours} hour${diffHours !== 1 ? 's' : ''} ago`
  } else if (diffDays < 7) {
    return `${diffDays} day${diffDays !== 1 ? 's' : ''} ago`
  } else {
    return date.toLocaleDateString('en-US', {
      year: 'numeric',
      month: 'short',
      day: 'numeric',
      hour: '2-digit',
      minute: '2-digit'
    })
  }
}

const ReportLink = ({ title, href, urlPrefix }) => (
  <div className="reports-link">
    <span className="reports-link-title">{title}:</span>
    <a className="admin-link reports-link-url" target="_blank" rel="noreferrer" href={href}>
      {urlPrefix}
    </a>
  </div>
)

ReportLink.propTypes = {
  title: PropTypes.string.isRequired,
  href: PropTypes.string.isRequired,
  urlPrefix: PropTypes.string.isRequired
}

const ReportsList = () => {
  const params = useParams()
  const { isAuthenticated } = useAuth()
  const polis2Access = usePolis2Access()
  const userContext = useUser()
  const conversationData = useConversationData()
  const [mod_level, setModLevel] = useState(-2)

  const [state, setState] = useState({
    loading: true,
    reports: [],
    dataLoaded: false
  })

  const [expandedReports, setExpandedReports] = useState(new Set())

  const getData = () => {
    const reportsPromise = PolisNet.polisGet('/api/v3/reports', {
      conversation_id: params.conversation_id
    })
    reportsPromise.then((reports) => {
      setState({
        loading: false,
        reports: reports,
        dataLoaded: true
      })
    })
  }

  useEffect(() => {
    // Load data if user is now a moderator and data hasn't been loaded
    if (!state.dataLoaded && isAdminOrMod(userContext, conversationData)) {
      getData()
    }
  }, [conversationData, isAuthenticated, userContext, state.dataLoaded])

  const createReportClicked = () => {
    PolisNet.polisPost('/api/v3/reports', {
      conversation_id: params.conversation_id,
      mod_level
    }).then(() => {
      getData()
    })
  }

  const toggleReportExpansion = (reportId) => {
    setExpandedReports((prev) => {
      const newSet = new Set(prev)
      if (newSet.has(reportId)) {
        newSet.delete(reportId)
      } else {
        newSet.add(reportId)
      }
      return newSet
    })
  }

  if (state.loading) {
    return <div className="admin-note reports-status">Loading Reports...</div>
  }

  return (
    <div className="admin-reports">
      <div className="admin-title">
        <h3>Reports</h3>
      </div>
      <div className="reports-create">
        {polis2Access === POLIS2_YES && (
          <div className="reports-levels">
            Select which comments will be visible in this report:
            <select
              className="admin-input reports-select"
              defaultValue={-2}
              onChange={(e) => setModLevel(e.target.value)}>
              <option value={-2}>Include all comments</option>
              <option value={-1}>Include all comments except for moderation rejections</option>
              <option value={0}>Include only moderator accepted comments</option>
            </select>
          </div>
        )}
        <button className="admin-button admin-primary" onClick={createReportClicked}>
          Create report link
        </button>
      </div>
      <div className="reports-rows">
        {state.reports
          .sort((a, b) => parseInt(b.modified) - parseInt(a.modified))
          .map((report) => {
            const isExpanded = expandedReports.has(report.report_id)
            const handleCardClick = () => {
              toggleReportExpansion(report.report_id)
            }

            return (
              <div key={report.report_id} className="reports-row">
                <Box
                  data-testid="report-list-item"
                  className="reports-toggle"
                  onClick={handleCardClick}>
                  <div className="reports-summary">
                    <span className="reports-when">
                      Modified {formatTimestamp(report.modified)}
                    </span>
                    <span className="reports-id">Report ID: {report.report_id}</span>
                  </div>

                  {polis2Access === POLIS2_YES && (
                    <div className="reports-scope">
                      <span>
                        {modMap[String(report.mod_level)] || modMap[Number(report.mod_level)]}
                      </span>
                    </div>
                  )}
                </Box>

                {/* Expandable Panel */}
                {isExpanded && (
                  <div className="reports-panel">
                    <span className="reports-panel-title">Report URLs</span>
                    <ReportLink
                      title="Standard Report"
                      href={`${Url.reportUrlPrefix}report/${report.report_id}`}
                      urlPrefix={`${Url.reportUrlPrefix}report/${report.report_id}`}
                    />
                    <ReportLink
                      title="Data Export"
                      href={`${Url.reportUrlPrefix}exportReport/${report.report_id}`}
                      urlPrefix={`${Url.reportUrlPrefix}exportReport/${report.report_id}`}
                    />
                    {polis2Access === POLIS2_YES && (
                      <>
                        <ReportLink
                          title="Topic"
                          href={`${Url.reportUrlPrefix}topicReport/${report.report_id}`}
                          urlPrefix={`${Url.reportUrlPrefix}topicReport/${report.report_id}`}
                        />
                        <ReportLink
                          title="Topics Viz"
                          href={`${Url.reportUrlPrefix}topicsVizReport/${report.report_id}`}
                          urlPrefix={`${Url.reportUrlPrefix}topicsVizReport/${report.report_id}`}
                        />
                        <ReportLink
                          title="Topic Stats"
                          href={`${Url.reportUrlPrefix}topicStats/${report.report_id}`}
                          urlPrefix={`${Url.reportUrlPrefix}topicStats/${report.report_id}`}
                        />
                        <ReportLink
                          title="Topic Map Narrative"
                          href={`${Url.reportUrlPrefix}topicMapNarrativeReport/${report.report_id}`}
                          urlPrefix={`${Url.reportUrlPrefix}topicMapNarrativeReport/${report.report_id}`}
                        />
                      </>
                    )}
                    {polis2Access === POLIS2_NO && polis2Signup() && (
                      <div className="reports-link">
                        <a
                          className="admin-link reports-link-url"
                          target="_blank"
                          rel="noreferrer"
                          href={POLIS2_SIGNUP_PATH}>
                          Polis 2
                        </a>
                      </div>
                    )}
                    {polis2Access === POLIS2_UNKNOWN && (
                      <span className="admin-note reports-access">{POLIS2_UNKNOWN_TEXT}</span>
                    )}
                  </div>
                )}
              </div>
            )
          })}
      </div>
    </div>
  )
}

export default ReportsList
