// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

import { useId, useMemo } from 'react'
import { VictoryChart, VictoryArea, VictoryAxis, VictoryContainer } from 'victory'
import victoryTheme, { chartPadding } from './victoryTheme'
import theme from '../../../theme'
import PropTypes from 'prop-types'

const dateFormat = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium' })

// The running count at each time. Of the times that share a pixel column only the last is kept,
// so a large conversation draws no more points than the chart can show. The first is always kept.
export const cumulativePoints = (sortedTimes, columns) => {
  const first = sortedTimes[0]
  const span = sortedTimes[sortedTimes.length - 1] - first || 1
  const columnOf = (time) => Math.floor(((time - first) / span) * columns)
  const points = []
  sortedTimes.forEach((time, i) => {
    const isLast = i === sortedTimes.length - 1
    if (i === 0 || isLast || columnOf(time) !== columnOf(sortedTimes[i + 1])) {
      points.push({ x: new Date(time), y: i + 1 })
    }
  })
  return points
}

// The running count on each local calendar day that has at least one of the times.
export const dailyTotals = (sortedTimes) => {
  const days = []
  let nextDay = -Infinity
  sortedTimes.forEach((time, i) => {
    if (time >= nextDay) {
      const midnight = new Date(time)
      midnight.setHours(0, 0, 0, 0)
      days.push({ day: midnight.getTime(), total: i + 1 })
      midnight.setDate(midnight.getDate() + 1)
      nextDay = midnight.getTime()
    } else {
      days[days.length - 1].total = i + 1
    }
  })
  return days
}

const MonitorChart = ({ people, event, times, size, height = size }) => {
  const id = useId()
  const titleId = `${id}-title`
  const summaryId = `${id}-summary`
  const { points, days } = useMemo(() => {
    const sortedTimes = [...times].sort((a, b) => a - b)
    return { points: cumulativePoints(sortedTimes, size), days: dailyTotals(sortedTimes) }
  }, [times, size])

  return (
    <figure className="stats-chart">
      <figcaption>
        <h2 id={titleId}>{`${people} over time`}</h2>
        <p className="admin-muted" id={summaryId}>
          {`${times.length} ${people.toLowerCase()}, by time of first ${event}`}
        </p>
      </figcaption>
      <div className="stats-chart-plot">
        <VictoryChart
          theme={victoryTheme}
          height={height}
          width={size}
          padding={chartPadding}
          minDomain={{ y: 0 }}
          domainPadding={{ x: 0, y: [0, 20] }}
          scale={{ x: 'time' }}
          containerComponent={
            <VictoryContainer aria-labelledby={titleId} aria-describedby={summaryId} />
          }>
          <VictoryAxis
            name={`${id}-time`}
            tickCount={size < 480 ? 3 : 5}
            style={{ grid: { stroke: 'transparent' } }}
          />
          {/* No more ticks than people, so that small counts have whole-number labels */}
          <VictoryAxis name={`${id}-count`} dependentAxis tickCount={Math.min(5, times.length)} />
          <VictoryArea
            interpolation="stepAfter"
            style={{ data: { fill: theme.colors.primary } }}
            data={points}
          />
        </VictoryChart>
      </div>
      <details className="stats-days">
        <summary>{`${people} by day`}</summary>
        <table>
          <caption>
            {`Running total on each day with a first ${event}, in this device's time zone`}
          </caption>
          <thead>
            <tr>
              <th scope="col">Date</th>
              <th scope="col">{people}</th>
            </tr>
          </thead>
          <tbody>
            {days.map(({ day, total }) => (
              <tr key={day}>
                <th scope="row">{dateFormat.format(day)}</th>
                <td>{total}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </details>
    </figure>
  )
}

MonitorChart.propTypes = {
  people: PropTypes.string.isRequired,
  event: PropTypes.string.isRequired,
  times: PropTypes.arrayOf(PropTypes.number).isRequired,
  size: PropTypes.number.isRequired,
  height: PropTypes.number
}

export default MonitorChart
