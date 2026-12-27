// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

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

const modOptions = [
  { value: -2, label: 'Include all comments' },
  { value: -1, label: 'Include all comments except for moderation rejections' },
  { value: 0, label: 'Include only moderator accepted comments' }
]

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
  <li className="reports-link">
    <span className="reports-link-title">{title}:</span>
    <a className="admin-link reports-link-url" target="_blank" rel="noreferrer" href={href}>
      {urlPrefix}
    </a>
  </li>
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
    dataLoaded: false,
    error: false
  })

  const [creating, setCreating] = useState(false)
  const [createError, setCreateError] = useState(false)

  const [expandedReports, setExpandedReports] = useState(new Set())

  // Null until the create section is first toggled; until then it is open only for an empty list.
  const [createOpen, setCreateOpen] = useState(null)

  // Handles its own failure, so a failed refresh is never reported as a failed creation.
  const getData = () => {
    const reportsPromise = PolisNet.polisGet('/api/v3/reports', {
      conversation_id: params.conversation_id
    })
    return reportsPromise
      .then((reports) => {
        setState({
          loading: false,
          reports: reports,
          dataLoaded: true,
          error: false
        })
      })
      .catch(() => {
        setState((prev) => ({ ...prev, loading: false, error: true }))
      })
  }

  useEffect(() => {
    // Load data if user is now a moderator and data hasn't been loaded
    if (!state.dataLoaded && isAdminOrMod(userContext, conversationData)) {
      getData()
    }
  }, [conversationData, isAuthenticated, userContext, state.dataLoaded])

  const retryClicked = () => {
    setState((prev) => ({ ...prev, loading: prev.reports.length === 0, error: false }))
    getData()
  }

  const createReportClicked = () => {
    if (creating) return
    setCreating(true)
    setCreateError(false)
    PolisNet.polisPost('/api/v3/reports', {
      conversation_id: params.conversation_id,
      mod_level
    })
      .then(() => getData())
      .catch(() => setCreateError(true))
      .finally(() => setCreating(false))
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
    return (
      <div className="admin-reports">
        <div className="admin-title">
          <h1>Reports</h1>
        </div>
        <p className="admin-note reports-status" role="status">
          Loading Reports...
        </p>
      </div>
    )
  }

  const hasReports = state.reports.length > 0

  return (
    <div className="admin-reports">
      <div className="admin-title">
        <h1>Reports</h1>
      </div>

      <section className="reports-list" aria-labelledby="reports-list-heading">
        <h2 id="reports-list-heading">Report links</h2>
        {state.error && (
          <div className="reports-status" role="alert">
            <p className="admin-error">
              Could not load reports.{' '}
              <button type="button" className="admin-link" onClick={retryClicked}>
                Retry
              </button>
            </p>
          </div>
        )}
        {!hasReports && !state.error && (
          <p className="admin-note reports-status">No reports yet.</p>
        )}
        {hasReports && (
          <ul className="reports-rows">
            {state.reports
              .sort((a, b) => parseInt(b.modified) - parseInt(a.modified))
              .map((report) => {
                const isExpanded = expandedReports.has(report.report_id)
                const panelId = `reports-links-${report.report_id}`
                const scope =
                  polis2Access === POLIS2_YES &&
                  (modMap[String(report.mod_level)] || modMap[Number(report.mod_level)])

                return (
                  <li key={report.report_id} className="reports-row">
                    <button
                      type="button"
                      className="reports-toggle"
                      data-testid="report-list-item"
                      aria-expanded={isExpanded}
                      aria-controls={isExpanded ? panelId : undefined}
                      onClick={() => toggleReportExpansion(report.report_id)}>
                      {scope && <span className="reports-scope">{scope}</span>}
                      <span className="reports-when">
                        Modified {formatTimestamp(report.modified)}
                      </span>
                      <span className="reports-id">Report ID: {report.report_id}</span>
                    </button>

                    {isExpanded && (
                      <div id={panelId} className="reports-panel">
                        <h3 className="reports-panel-title">Report URLs</h3>
                        <ul className="reports-links">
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
                            <li className="reports-link">
                              <a
                                className="admin-link reports-link-url"
                                target="_blank"
                                rel="noreferrer"
                                href={POLIS2_SIGNUP_PATH}>
                                Polis 2
                              </a>
                            </li>
                          )}
                        </ul>
                        {polis2Access === POLIS2_UNKNOWN && (
                          <p className="admin-note reports-access">{POLIS2_UNKNOWN_TEXT}</p>
                        )}
                      </div>
                    )}
                  </li>
                )
              })}
          </ul>
        )}
      </section>

      <details
        className="reports-new"
        open={createOpen ?? !hasReports}
        onToggle={(e) => {
          const { open } = e.currentTarget
          if (open !== (createOpen ?? !hasReports)) setCreateOpen(open)
        }}>
        <summary>
          <h2>Create a report</h2>
        </summary>
        <div className="reports-create">
          {polis2Access === POLIS2_YES && (
            <fieldset className="reports-levels">
              <legend>Select which comments will be visible in this report:</legend>
              {modOptions.map(({ value, label }) => (
                <label key={value}>
                  <input
                    type="radio"
                    name="reports-mod-level"
                    value={value}
                    checked={Number(mod_level) === value}
                    onChange={(e) => setModLevel(e.target.value)}
                  />
                  <span>{label}</span>
                </label>
              ))}
            </fieldset>
          )}
          <button
            type="button"
            className="admin-button admin-primary"
            disabled={creating}
            onClick={createReportClicked}>
            Create report link
          </button>
          {createError && (
            <div className="reports-status" role="alert">
              <p className="admin-error">Could not create the report link. Please try again.</p>
            </div>
          )}
        </div>
      </details>
    </div>
  )
}

export default ReportsList
