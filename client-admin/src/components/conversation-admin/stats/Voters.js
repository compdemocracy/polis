// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

import PropTypes from 'prop-types'
import MonitorChart from './MonitorChart'

const Voters = ({ size, height, firstVoteTimes }) => {
  if (firstVoteTimes.length <= 1) return null /* no area chart with 1 data point */
  return (
    <MonitorChart people="Voters" event="vote" times={firstVoteTimes} size={size} height={height} />
  )
}

Voters.propTypes = {
  size: PropTypes.number.isRequired,
  height: PropTypes.number,
  firstVoteTimes: PropTypes.array.isRequired
}

export default Voters
